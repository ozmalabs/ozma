"""Run sequential fresh-decoder comparisons on a generated local fixture."""
import csv
import io
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile


def summarize(rows, runs):
    if len(rows) != 24 * runs:
        raise ValueError('incomplete decoder run')
    for i, row in enumerate(rows):
        if ((int(row['run']), int(row['seq'])) != divmod(i, 24)
                or int(row['key']) != int(i % 12 == 0)):
            raise ValueError(f'unexpected picture at {i}')
    print(rows[0]['provider'], 'first run us', int(rows[0]['open_us']) + int(rows[0]['decode_us']))
    for label, times in [
        ('first', [int(r['open_us']) + int(r['decode_us']) for r in rows if r['seq'] == '0']),
        ('refresh', [int(r['decode_us']) for r in rows if r['seq'] == '12']),
        ('dependent', [int(r['decode_us']) for r in rows if r['key'] == '0']),
    ]:
        times.sort()
        print(label, 'median us', statistics.median(times), 'p95 us', times[(95*len(times)-1)//100])


def main(oracle, probe, destination, *devices):
    runs = 20
    providers = ['ffmpeg']
    for device in devices:
        if device not in ('0', '1'):
            raise ValueError('use PCI-ordered GPU 0 or 1')
        providers.extend(['cuda'+device, 'reuse'+device, 'cuvid'+device])
    env = dict(os.environ, CUDA_DEVICE_ORDER='PCI_BUS_ID')
    with tempfile.TemporaryDirectory() as tmp, open(destination, 'x', newline='') as out:
        fixture = Path(tmp) / 'avc.bin'
        for name in ['openh264', *providers]:
            cmd = [oracle, fixture] if name == 'openh264' else [probe, fixture, name]
            result = subprocess.run([*cmd, str(runs)], env=env, text=True, stdout=subprocess.PIPE,
                                    timeout=120)
            if result.returncode == 9 and name.startswith('cuvid'):
                print(name, 'ineligible: no immediate correctly timed picture', file=sys.stderr)
                continue
            result.check_returncode()
            rows = list(csv.DictReader(io.StringIO(result.stdout)))
            summarize(rows, runs)
            writer = csv.DictWriter(out, fieldnames=rows[0].keys(), lineterminator='\n')
            if name == 'openh264':
                writer.writeheader()
            writer.writerows(rows)
            out.flush()


if __name__ == '__main__':
    main(*sys.argv[1:])
