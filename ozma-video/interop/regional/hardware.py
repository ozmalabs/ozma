"""EF: short offline FFmpeg CPU/NVIDIA comparison on local synthetic video."""

import csv
import hashlib
import json
import math
import os
from pathlib import Path
import subprocess
import tempfile
import time


W, H, N = 320, 192, 8
FRAME = W * H * 3 // 2
LIMIT = FRAME * N
FLOOR = 32
REPORT = Path('/tmp/opencode/ov-ef.json')
FF = ['ffmpeg', '-nostdin', '-v', 'error', '-xerror', '-filter_threads', '1',
      '-threads', '1']
CODECS = {
    'h264': ('libx264', 'h264', ['-preset', 'veryfast']),
    'hevc': ('libx265', 'hevc', ['-preset', 'veryfast', '-x265-params',
                                 'pools=none:frame-threads=1:log-level=error']),
    'av1': ('libaom-av1', 'libdav1d', ['-cpu-used', '8', '-b:v', '0']),
}


class Unavailable(Exception):
    def status(self):
        markers = ('No capable devices found', 'is not supported', 'Unknown encoder',
                   'Unknown decoder')
        return 'unsupported' if any(m in str(self) for m in markers) else 'error'


def run(args, gpu=None):
    env = os.environ.copy()
    if gpu:
        env['CUDA_VISIBLE_DEVICES'] = gpu
    start = time.perf_counter()
    result = subprocess.run(args, capture_output=True, env=env, timeout=12)
    elapsed = round((time.perf_counter() - start) * 1000, 2)
    if result.returncode:
        raise Unavailable(result.stderr.decode(errors='replace').strip()[:700]
                          or f'exit {result.returncode}')
    return result.stdout, elapsed


def measure(source, pixels):
    if len(pixels) != LIMIT:
        raise ValueError(f'unexpected decoded length {len(pixels)}')
    worst = max(sum((a - b) ** 2 for a, b in zip(source[i:i + W*H], pixels[i:i + W*H]))
                for i in range(0, LIMIT, FRAME))
    db = 10 * math.log10(255**2 * W * H / worst) if worst else math.inf
    return {'frames': N, 'worst_y_psnr_db': round(db, 3) if worst else 'exact',
            'quality_pass': db >= FLOOR, 'sha256': hashlib.sha256(pixels).hexdigest()}


def decode(path, source, codec, gpu=None):
    decoder = codec + '_cuvid' if gpu else CODECS[codec][1]
    pixels, ms = run(FF + ['-c:v', decoder, '-i', str(path), '-frames:v', str(N+1),
                           '-threads', '1', '-pix_fmt', 'yuv420p', '-f', 'rawvideo', '-'], gpu)
    return pixels, dict(measure(source, pixels), decoder=decoder, ms=ms)


def candidate(raw, source, codec, gpu):
    cpu, _, opts = CODECS[codec]
    encoder = codec + '_nvenc' if gpu else cpu
    settings = (['-preset', 'p4', '-rc', 'constqp', '-qp', '24'] if gpu
                else opts + ['-crf', '24'])
    row = dict(codec=codec, encoder=encoder, device=gpu or 'cpu', eligible=False)
    path = raw.with_suffix('.mkv')
    try:
        _, row['encode_ms'] = run(FF + ['-f', 'rawvideo', '-pix_fmt', 'yuv420p',
            '-s', f'{W}x{H}', '-r', '30', '-i', str(raw), '-frames:v', str(N),
            '-threads', '1', '-c:v', encoder, *settings, '-g', str(N), '-fs', str(LIMIT),
            '-y', str(path)], gpu)
        row['container_bytes'] = path.stat().st_size
        if not 0 < row['container_bytes'] <= LIMIT:
            raise ValueError('encoded size outside budget')
        probe, _ = run(['ffprobe', '-v', 'error', '-select_streams', 'v:0',
                        '-show_entries', 'stream=codec_name,width,height,pix_fmt',
                        '-of', 'json', str(path)])
        stream, = json.loads(probe)['streams']
        row['stream'] = stream
        if stream != dict(codec_name=codec, width=W, height=H, pix_fmt='yuv420p'):
            raise ValueError('unexpected stream format')
        reference, row['cpu_decode'] = decode(path, source, codec)
    except Unavailable as e:
        row.update(status=e.status() if gpu and 'encode_ms' not in row else 'error',
                   reason=str(e))
        return row, None
    except (ValueError, subprocess.TimeoutExpired) as e:
        row.update(status='invalid', reason=str(e))
        return row, None
    row.update(status='verified', eligible=row['cpu_decode']['quality_pass'])
    return row, reference


def compare(path, source, codec, gpu, reference):
    try:
        pixels, data = decode(path, source, codec, gpu)
    except Unavailable as e:
        return dict(status=e.status(), reason=str(e), eligible=False)
    except (ValueError, subprocess.TimeoutExpired) as e:
        return dict(status='invalid', reason=str(e), eligible=False)
    same = pixels == reference
    return dict(data, status='verified' if same else 'mismatch',
                cpu_byte_equal=same, eligible=same and data['quality_pass'])


def main():
    measured_at = time.time()  # Age the entire snapshot from the first observation.
    inventory, _ = run(['nvidia-smi', '--query-gpu=uuid,name,pci.bus_id', '--format=csv,noheader'])
    devices = {uuid: dict(name=name, pci=pci) for uuid, name, pci in
               list(csv.reader(inventory.decode().splitlines(), skipinitialspace=True))[:2]}
    rows = []
    REPORT.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=REPORT.parent) as tmp:
        raw = Path(tmp) / 'source.yuv'
        source, _ = run(FF + ['-f', 'lavfi', '-i', f'testsrc2=size={W}x{H}:rate=30',
            '-frames:v', str(N), '-threads', '1', '-pix_fmt', 'yuv420p', '-f', 'rawvideo', '-'])
        if len(source) != LIMIT:
            raise ValueError('invalid fixture')
        raw.write_bytes(source)
        for codec in CODECS:
            for gpu in [None, *devices]:
                row, reference = candidate(raw, source, codec, gpu)
                rows.append(row)
                if reference is not None:
                    row['hardware_decode'] = {
                        target: compare(raw.with_suffix('.mkv'), source, codec, target, reference)
                        for target in ([gpu] if gpu else devices)}
    report = dict(measured_at=measured_at, ffmpeg=run(['ffmpeg', '-version'])[0].decode().splitlines()[0],
                  devices=devices, source=dict(pattern='testsrc2', frames=N, width=W, height=H,
                  fps=30, format='yuv420p', sha256=hashlib.sha256(source).hexdigest()),
                  max_container_bytes=LIMIT, min_worst_y_psnr_db=FLOOR, candidates=rows)
    REPORT.write_text(json.dumps(report, indent=2) + '\n')
    for row in rows:
        print(row['encoder'], row['status'], row.get('reason', ''),
              row.get('cpu_decode', {}).get('worst_y_psnr_db'),
              [d['status'] for d in row.get('hardware_decode', {}).values()])
    for row in rows:
        if row['device'] == 'cpu' and not row['eligible']:
            raise SystemExit('CPU baseline failed')
        for result in [row, *row.get('hardware_decode', {}).values()]:
            if result['status'] != 'unsupported' and not result['eligible']:
                raise SystemExit('Verification failed; see report')


if __name__ == '__main__':
    main()
