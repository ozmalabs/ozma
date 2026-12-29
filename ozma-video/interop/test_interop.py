"""Run with python3 test_interop.py from this directory."""
import http.client
from pathlib import Path
import re
import subprocess as sp
import tempfile
import threading
import unittest
import xml.etree.ElementTree as ET
from http.server import BaseHTTPRequestHandler, HTTPServer


ROOT = Path(__file__).resolve().parent
TARGET = ROOT / 'target'
HELPER = TARGET / 'debug/ov-interop'
FF = ['ffmpeg', '-nostdin', '-v', 'error', '-xerror']
SOURCE = ['-f', 'lavfi', '-i', 'testsrc2=size=320x180:rate=25',
          '-c:v', 'libx264', '-threads', '1', '-profile:v', 'baseline',
          '-tune', 'zerolatency', '-g', '25', '-sc_threshold', '0']


def decoded(path=None, data=None):
    return sp.check_output(FF + ['-protocol_whitelist', 'file,pipe', '-i',
                           path or 'pipe:0', '-f', 'rawvideo', '-pix_fmt', 'yuv420p',
                           'pipe:1'], input=data, timeout=15)


def box_ranges(path):
    data = path.read_bytes()
    offset = 0
    while data:
        size = int.from_bytes(data[:4], 'big')
        if not 8 <= size <= len(data):
            raise ValueError(f'bad fixture box in {path}')
        yield offset, data[4:8]
        offset += size
        data = data[size:]


def boxes(path):
    return [kind for _, kind in box_ranges(path)]


def partial_playlist(live, chunks):
    # Static snapshot: group five complete frame fragments per 200 ms part.
    lines = ['#EXTM3U', '#EXT-X-VERSION:9', '#EXT-X-TARGETDURATION:1',
             '#EXT-X-SERVER-CONTROL:PART-HOLD-BACK=0.600',
             '#EXT-X-PART-INF:PART-TARGET=0.200', '#EXT-X-MEDIA-SEQUENCE:1',
             '#EXT-X-MAP:URI="init-stream0.m4s"']
    for chunk in chunks:
        offsets = [pos for pos, kind in box_ranges(chunk) if kind == b'moof']
        bounds = [0, *offsets[5::5], chunk.stat().st_size]
        for start, end in zip(bounds, bounds[1:]):
            lines.append(f'#EXT-X-PART:DURATION=0.200,URI="{chunk.name}",'
                         f'BYTERANGE="{end-start}@{start}"' + ('' if start else ',INDEPENDENT=YES'))
        lines.extend(['#EXTINF:1.000,', chunk.name])
    path = live / 'parts.m3u8'
    path.write_text('\n'.join(lines + ['#EXT-X-ENDLIST', '']))
    return path


class Packaging(unittest.TestCase):
    def test_avc(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            def run(*args):
                sp.run(FF + list(args), cwd=root, check=True, timeout=20)

            run(*SOURCE, '-t', '3', 'source.mp4')
            reference = decoded(root / 'source.mp4')
            self.assertEqual(len(reference), 75 * 320 * 180 * 3 // 2)
            copy = ['-i', 'source.mp4', '-c', 'copy']
            run(*copy, '-f', 'hls', '-hls_time', '1', '-hls_segment_type', 'fmp4',
                '-hls_flags', 'independent_segments', 'avc.m3u8')
            playlist = (root / 'avc.m3u8').read_text()
            for tag in ['#EXT-X-MAP:URI="init.mp4"', '#EXT-X-INDEPENDENT-SEGMENTS',
                        '#EXT-X-ENDLIST']:
                self.assertIn(tag, playlist)
            self.assertEqual(playlist.count('#EXTINF:'), 3)
            self.assertIn(b'moov', boxes(root / 'init.mp4'))
            for i in range(3):
                self.assertIn(b'moof', boxes(root / f'avc{i}.m4s'))
            self.assertTrue(decoded(root / 'avc.m3u8') == reference)

            help_text = sp.check_output(['ffmpeg', '-hide_banner', '-h', 'muxer=dash'], text=True)
            dash = ['-f', 'dash', '-seg_duration', '1', '-use_template', '1', '-use_timeline', '1']
            run(*copy, *dash, 'index.mpd')
            rep = ET.parse(root / 'index.mpd').find('.//{*}Representation')
            self.assertTrue(rep.get('codecs').startswith('avc1.'))
            self.assertIn(b'moov', boxes(root / 'init-stream0.m4s'))
            chunks = sorted(root.glob('chunk-stream0-*.m4s'))
            self.assertEqual(len(chunks), 3)
            self.assertTrue(decoded(root / 'index.mpd') == reference)

            if not all(flag in help_text for flag in ['-streaming', '-ldash']):
                print('LDASH unavailable; baseline packaging verified')
                return
            live = root / 'live'
            live.mkdir()
            flags = ['-streaming', '1', '-ldash', '1']
            if '-lhls' in help_text:
                flags += ['-strict', 'experimental', '-lhls', '1']
            # Sample the transient manifests before FFmpeg finalizes the MPD.
            seen = set()
            with sp.Popen(FF + ['-progress', 'pipe:1', '-re', '-i', '../source.mp4',
                               '-c', 'copy', *dash, *flags, 'live.mpd'], cwd=live,
                          stdout=sp.PIPE, text=True) as proc:
                for line in proc.stdout:
                    if line.startswith('progress='):
                        for pattern in ['*.mpd', '*.m3u8']:
                            for path in live.glob(pattern):
                                text = path.read_text()
                                for marker in ['type="dynamic"', 'availabilityTimeOffset=',
                                               '#EXT-X-PREFETCH:', '#EXT-X-PART:']:
                                    if marker in text:
                                        seen.add(marker)
                self.assertEqual(proc.wait(), 0)
            chunks = sorted(live.glob('chunk*.m4s'))
            counts = [boxes(p).count(b'moof') for p in chunks]
            print('Live markers:', sorted(seen), 'moofs:', counts)
            self.assertIn('type="dynamic"', seen)
            self.assertEqual(counts, [25] * 3)
            self.assertTrue(decoded(live / 'live.mpd') == reference)
            if '-lhls' in flags:
                self.assertTrue(decoded(live / 'media_0.m3u8') == reference)
            parts = partial_playlist(live, chunks)
            self.assertTrue(decoded(parts) == reference)  # full-segment fallback
            ranges = re.findall(r'URI="([^"]+)",BYTERANGE="(\d+)@(\d+)"', parts.read_text())
            self.assertEqual(len(ranges), 15)
            init = (live / 'init-stream0.m4s').read_bytes()
            for i, (name, size, start) in enumerate(ranges):
                with (live / name).open('rb') as stream:
                    stream.seek(int(start))
                    part = stream.read(int(size))
                if i % 5 == 0:
                    prefix = init
                prefix += part
                # Each prefix must decode without any bytes from later parts.
                length = len(reference) // 15
                self.assertTrue(decoded(data=prefix) == reference[(i//5)*5*length:(i+1)*length])


SDP = 'application/sdp'
FRAG = 'application/trickle-ice-sdpfrag'
ROLES = {'/whip': ('sendonly', 'recvonly'), '/whep': ('recvonly', 'sendonly')}


def description(direction, pt, answer=False):
    # Deliberately inert test credentials and fingerprint. No ICE agent.
    lines = ['v=0', 'o=- 1 1 IN IP4 127.0.0.1', 's=-', 't=0 0', 'a=group:BUNDLE 0',
             f'm=video 9 UDP/TLS/RTP/SAVPF {pt}', 'c=IN IP4 127.0.0.1', 'a=mid:0',
             'a=' + direction, 'a=rtcp-mux', 'a=ice-options:trickle',
             'a=ice-ufrag:' + ('answer' if answer else 'offer'),
             'a=ice-pwd:syntheticFixtureOnly123456',
             'a=fingerprint:sha-256 ' + ':'.join(['AB'] * 32),
             'a=setup:' + ('passive' if answer else 'actpass'),
             f'a=rtpmap:{pt} H264/90000',
             f'a=fmtp:{pt} packetization-mode=1;profile-level-id=42e01f']
    return ('\r\n'.join(lines) + '\r\n').encode()


class Endpoint(BaseHTTPRequestHandler):
    """One synthetic resource per role, intentionally narrow SDP profile."""
    def log_message(self, *args):
        pass

    def do_POST(self):
        if self.path not in ROLES:
            return self.send_error(404)
        if self.headers.get_content_type() != SDP:
            return self.send_error(415)
        offer = self.rfile.read(int(self.headers.get('Content-Length', 0)))
        result = sp.run([HELPER], input=offer, stdout=sp.PIPE, timeout=5)
        if result.returncode:
            return self.send_error(406)
        pt = int(result.stdout)
        incoming, outgoing = ROLES[self.path]
        lines = offer.splitlines()
        directions = {b'a=sendonly', b'a=recvonly', b'a=sendrecv', b'a=inactive'}
        if (directions.intersection(lines) != {f'a={incoming}'.encode()}
                or sum(line.startswith(b'm=') for line in lines) != 1
                or b'a=rtcp-mux' not in lines or b'a=mid:0' not in lines
                or f'a=rtpmap:{pt} H264/90000'.encode() not in lines
                or not any(line.startswith(f'a=fmtp:{pt} '.encode()) and
                           re.search(rb'(?: |;)packetization-mode=1(?:;|$)', line)
                           for line in lines)):
            return self.send_error(406)
        resource = self.path + '/fixture'
        self.server.sessions[resource] = pt
        self.send_response(201)
        self.send_header('Location', resource)
        self.send_header('Content-Type', SDP)
        self.send_header('ETag', '"fixture"')
        self.end_headers()
        self.wfile.write(description(outgoing, pt, True))

    def do_PATCH(self):
        if self.path not in self.server.sessions:
            return self.send_error(404)
        if self.headers.get_content_type() != FRAG:
            return self.send_error(415)
        if self.headers.get('If-Match') != '"fixture"':
            return self.send_error(412)
        fragment = self.rfile.read(int(self.headers.get('Content-Length', 0)))
        if fragment != candidate(self.server.sessions[self.path]):
            return self.send_error(400)
        self.send_response(204)
        self.end_headers()

    def do_DELETE(self):
        if self.server.sessions.pop(self.path, None) is None:
            return self.send_error(404)
        self.send_response(200)
        self.end_headers()


def candidate(pt):
    return ('a=ice-ufrag:offer\r\na=ice-pwd:syntheticFixtureOnly123456\r\n'
            f'm=video 9 UDP/TLS/RTP/SAVPF {pt}\r\na=mid:0\r\n'
            'a=candidate:1 1 UDP 2130706431 127.0.0.1 55000 typ host\r\n').encode()


class Signaling(unittest.TestCase):
    def test_roles(self):
        sp.run(['cargo', 'build', '--quiet', '--offline', '--target-dir', TARGET],
               cwd=ROOT, check=True)
        server = HTTPServer(('127.0.0.1', 0), Endpoint)
        server.sessions = {}
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        self.addCleanup(server.server_close)
        self.addCleanup(worker.join)
        self.addCleanup(server.shutdown)

        def request(status, method, path, data=b'', mime=SDP, tag=''):
            conn = http.client.HTTPConnection(*server.server_address, timeout=5)
            try:
                conn.request(method, path, data, {'Content-Type': mime, 'If-Match': tag})
                response = conn.getresponse()
                self.assertEqual(response.status, status)
                return response.headers, response.read()
            finally:
                conn.close()

        with tempfile.TemporaryDirectory() as tmp:
            frame = Path(tmp) / 'idr.h264'
            sp.run(FF + SOURCE + ['-frames:v', '1', frame], check=True)
            for path, pt in [('/whip', 107), ('/whep', 119)]:
                incoming, outgoing = ROLES[path]
                offer = description(incoming, pt).replace(
                    f'SAVPF {pt}'.encode(), f'SAVPF 96 {pt}'.encode()) + b'a=rtpmap:96 VP8/90000\r\n'
                request(415, 'POST', path, offer, 'text/plain')
                request(406, 'POST', path, description(outgoing, pt))
                request(406, 'POST', path, offer.replace(b'H264', b'VP8'))
                request(406, 'POST', path, offer.replace(b'mode=1', b'mode=0'))
                headers, answer = request(201, 'POST', path, offer)
                self.assertEqual(headers.get_content_type(), SDP)
                self.assertEqual(answer, description(outgoing, pt, True))
                location = headers['Location']
                request(412, 'PATCH', location, candidate(pt), FRAG, '"old"')
                request(400, 'PATCH', location, b'bad', FRAG, headers['ETag'])
                request(204, 'PATCH', location, candidate(pt), FRAG, headers['ETag'])
                unit = sp.check_output([HELPER, frame], input=answer, timeout=5)
                self.assertEqual(decoded(frame), decoded(data=unit))
                request(200, 'DELETE', location)
                request(404, 'DELETE', location)


if __name__ == '__main__':
    unittest.main(verbosity=2)
