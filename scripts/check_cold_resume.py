"""Pair two raw Android results with the exact local synthetic asset."""
import argparse
import hashlib
from pathlib import Path
import re


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def parse(raw, phase):
    lines = raw.splitlines()
    require(len(lines) == 3 and lines[-1] == 'INSTRUMENTATION_CODE: -1', phase + ': unexpected output or result code')
    require('INSTRUMENTATION_RESULT: cold=' + phase + '-passed' in lines[:2], phase + ': missing success')
    prefix = 'INSTRUMENTATION_RESULT: evidence='
    value = next((line[len(prefix):] for line in lines[:2] if line.startswith(prefix)), '')
    fields = value.split(';')
    names = ['writer', 'written', 'sha256', 'duration', 'saved']
    names += ['initial', 'red', 'green'] if phase == 'save' else ['reader', 'initial', 'seek', 'playing', 'green', 'blue']
    names += ['stop', 'release']
    require([f.partition('=')[0] for f in fields] == names, phase + ': missing, duplicate or unexpected field')
    out = {}
    for name, field in zip(names, fields):
        item = field.partition('=')[2]
        if name in ('stop', 'release'):
            require(item == 'ok', phase + ': incomplete cleanup')
        elif name == 'sha256':
            require(re.fullmatch('[a-f0-9]{64}', item), 'invalid asset digest')
            out[name] = item
        else:
            count = 2 if name in ('writer', 'reader') else 5 if name in ('red', 'green', 'blue') else 1
            parts = item.split(',')
            require(len(parts) == count and all(re.fullmatch(r'0|[1-9][0-9]{0,17}', v) for v in parts), 'malformed ' + name)
            out[name] = tuple(map(int, parts)) if count > 1 else int(item)
    return out


def frame(values, channel, low, high, previous=1):
    ms, updates, *rgb = values
    primary = rgb.pop(channel)
    require(low <= ms <= high and previous < updates <= 2147483647 and
            90 <= primary <= 255 and primary >= max(rgb) + 60, 'invalid frame ' + str(values))


def verify(save, resume, digest, save_status, resume_status):
    require(save_status == resume_status == 0, 'nonzero producer status')
    a, b = parse(save, 'save'), parse(resume, 'resume')
    require(all(a[k] == b[k] for k in ('writer', 'written', 'sha256', 'duration', 'saved')), 'checkpoint mismatch')
    require(a['sha256'] == digest and 11800 <= a['duration'] <= 12200, 'resource mismatch')
    pid, start = a['writer']
    other, later = b['reader']
    require(0 < min(pid, other) and pid != other and 0 < start < a['written'] < later <= a['written'] + 180000,
            'no distinct recent reader process')
    require(max(a['initial'], b['initial']) <= 250, 'player did not start fresh')
    frame(a['red'], 0, 500, 3500)
    frame(a['green'], 1, 5000, 5800, a['red'][1])
    saved, seek, playing = a['saved'], b['seek'], b['playing']
    require(5000 <= saved <= 6100 and 0 <= saved - a['green'][0] <= 250, 'invalid saved position')
    require(max(saved, seek, playing) - min(saved, seek, playing) <= 250, 'seek or playback mismatch')
    frame(b['green'], 1, max(6200, max(seek, playing) + 150), 7700)
    frame(b['blue'], 2, 8300, 11500, b['green'][1])


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    for phase in ('save', 'resume'):
        parser.add_argument('--' + phase, type=Path, required=True)
        parser.add_argument('--' + phase + '-status', type=int, required=True)
    parser.add_argument('--asset', type=Path, required=True)
    args = parser.parse_args()
    try:
        verify(args.save.read_text(encoding='ascii'), args.resume.read_text(encoding='ascii'),
               hashlib.sha256(args.asset.read_bytes()).hexdigest(), args.save_status, args.resume_status)
    except (ValueError, OSError) as exc:
        raise SystemExit(str(exc))
    print('Paired cold resume evidence passed')
