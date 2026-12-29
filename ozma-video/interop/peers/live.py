# SPDX-License-Identifier: AGPL-3.0-only
"""Loopback WHIP -> decoded video -> WHEP integration check."""

import asyncio
import subprocess
import sys
from unittest.mock import patch

from aiohttp import ClientSession, web
from aiortc import (
    RTCConfiguration, RTCPeerConnection, RTCRtpSender, RTCSessionDescription,
    VideoStreamTrack,
)
from av import VideoFrame

HOST = '127.0.0.1'
SDP = 'application/sdp'
CODECS = [c for c in RTCRtpSender.getCapabilities('video').codecs
          if c.mimeType == 'video/H264'][:1]


class Counter(VideoStreamTrack):
    """Four vertical bars encode a changing frame number in luma."""

    async def recv(self):
        pts, base = await self.next_timestamp()
        number = int(pts * base * 30) % 16
        frame = VideoFrame(320, 192, 'yuv420p')
        frame.pts, frame.time_base = pts, base
        y, u, v = frame.planes
        row = b''.join(bytes([220 if number & (1 << i) else 32]) * 80
                       for i in range(4))
        y.update(row.ljust(y.line_size, b'\0') * frame.height)
        for plane in (u, v):
            plane.update(bytes([128]) * plane.buffer_size)
        return frame


def read_counter(frame):
    assert (frame.width, frame.height) == (320, 192)
    plane = frame.planes[0]
    pixels = memoryview(plane)
    levels = [pixels[96 * plane.line_size + x] for x in (40, 120, 200, 280)]
    assert all(min(abs(y - 32), abs(y - 220)) < 15 for y in levels), levels
    return sum((y > 128) << i for i, y in enumerate(levels))


class Bridge(VideoStreamTrack):
    def __init__(self, track):
        super().__init__()
        self.track = track
        self.received = []

    async def recv(self):
        frame = await self.track.recv()
        self.received.append(read_counter(frame))
        return frame


def check_local(sdp):
    candidates = [line.split() for line in sdp.splitlines()
                  if line.startswith('a=candidate:')]
    assert candidates and all(c[4] == HOST and c[7] == 'host' for c in candidates)
    assert 'a=end-of-candidates' in sdp and 'a=fingerprint:' in sdp


async def report(name, pc):
    assert pc.iceConnectionState == 'completed' and pc.connectionState == 'connected'
    transceiver, = pc.getTransceivers()
    dtls = transceiver.sender.transport
    assert dtls.state == 'connected'
    profile = dtls._ssl.get_selected_srtp_profile()
    assert profile
    sending = transceiver.currentDirection == 'sendonly'
    kind = 'outbound-rtp' if sending else 'inbound-rtp'
    stream, = [s for s in (await pc.getStats()).values() if s.type == kind]
    packets = stream.packetsSent if sending else stream.packetsReceived
    assert packets >= 32
    print(name, 'ICE completed, DTLS connected,', profile.decode(), kind, packets)


async def test(helper):
    peers = {name: RTCPeerConnection(RTCConfiguration(iceServers=[]))
             for name in ('publisher', 'whip', 'whep', 'subscriber')}
    offers = {}
    bridge = None

    async def post(request):
        nonlocal bridge
        role = request.match_info['role']
        offer = await request.text()
        # Only process the exact locally generated SDP, even on shared hosts.
        if request.content_type != SDP or offer != offers.get(role):
            raise web.HTTPBadRequest()
        del offers[role]
        pt = int(subprocess.check_output([helper], input=offer, text=True, timeout=3))
        pc = peers[role]
        await pc.setRemoteDescription(RTCSessionDescription(offer, 'offer'))
        transceiver, = pc.getTransceivers()
        transceiver.setCodecPreferences(CODECS)
        if role == 'whip':
            transceiver.direction = 'recvonly'
            bridge = Bridge(transceiver.receiver.track)
        else:
            transceiver.direction = 'sendonly'
            transceiver.sender.replaceTrack(bridge)
        await pc.setLocalDescription(await pc.createAnswer())
        answer = pc.localDescription.sdp
        check_local(answer)
        assert f'a=rtpmap:{pt} H264/90000' in answer
        print(role, 'Ozma H264 PT', pt)
        return web.Response(status=201, content_type=SDP, body=answer.encode(),
                            headers={'Location': '/session/' + role})

    async def delete(request):
        await peers[request.match_info['role']].close()
        return web.Response(status=204)

    app = web.Application()
    app.router.add_post('/{role:whip|whep}', post)
    app.router.add_delete('/session/{role:whip|whep}', delete)
    runner = web.AppRunner(app)
    await runner.setup()
    try:
        await web.TCPSite(runner, HOST, 0).start()
        port = runner.addresses[0][1]
        async with ClientSession(base_url=f'http://{HOST}:{port}') as client:
            locations = []
            for role, name, source, direction in (
                ('whip', 'publisher', Counter(), 'sendonly'),
                ('whep', 'subscriber', 'video', 'recvonly'),
            ):
                pc = peers[name]
                video = pc.addTransceiver(source, direction=direction)
                video.setCodecPreferences(CODECS)
                await pc.setLocalDescription(await pc.createOffer())
                offer = pc.localDescription.sdp
                check_local(offer)
                offers[role] = offer
                async with client.post('/' + role, data=offer.encode(),
                                       headers={'Content-Type': SDP},
                                       allow_redirects=False) as response:
                    assert response.status == 201 and response.content_type == SDP
                    locations.append(response.headers['Location'])
                    answer = await response.text()
                    await pc.setRemoteDescription(RTCSessionDescription(answer, 'answer'))
                assert video.currentDirection == direction

            receiver, = peers['subscriber'].getReceivers()
            decoded = []
            last = -1
            for _ in range(32):
                frame = await receiver.track.recv()
                assert frame.pts > last
                last = frame.pts
                decoded.append(read_counter(frame))
            assert decoded == list(range(16)) * 2, decoded
            assert decoded == bridge.received[:32], (decoded, bridge.received)
            print('Matched 32 decoded 320x192 frames across both legs:', decoded)
            for name, pc in peers.items():
                await report(name, pc)
            for location in reversed(locations):
                async with client.delete(location, allow_redirects=False) as response:
                    assert response.status == 204
            assert all(peers[r].connectionState == 'closed' for r in ('whip', 'whep'))
    finally:
        await runner.cleanup()
        await asyncio.gather(*(pc.close() for pc in peers.values()))


if __name__ == '__main__':
    if not __debug__:
        sys.exit('Run without -O: this test requires assertions')
    # Restrict gathering before aioice binds any candidate sockets.
    with patch('aioice.ice.get_host_addresses', return_value=[HOST]):
        asyncio.run(asyncio.wait_for(test(sys.argv[1]), timeout=20))
