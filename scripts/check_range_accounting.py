"""Check optional range accounting separately from the playback verdict."""
from pathlib import Path
import re
import runpy
import sys


PREFIX = 'INSTRUMENTATION_RESULT: accounting='
FORMAT = re.compile(r'v1;positive=([0-9]{1,4});unique=([0-9]{1,5});repeat=([0-9]{1,9});'
                    r'lru=4096,4,([0-9]{1,5}),([0-9]{1,5}),([0-9]{1,9})')


def consistent(value, evidence, size):
    match = FORMAT.fullmatch(value)
    if not match:
        return False
    positive, unique, repeated, touches, misses, fetched = map(int, match.groups())
    calls, _, delivered, _, high, tails, eof = map(int, evidence['reads'].split(','))
    if not (1 <= positive <= calls - eof and tails <= positive and
            1 <= unique <= high and unique + repeated == delivered and
            positive <= touches <= positive * ((high + 4095) // 4096) and
            (unique + 4095) // 4096 <= misses <= touches and unique <= fetched <= misses * 4096):
        return False
    # Whole pages, except the last page which is clipped on every miss.
    padding = (-size) % 4096
    deficit = misses * 4096 - fetched
    if padding == 0 or high <= size - (size % 4096):
        if deficit:
            return False
    elif not (deficit % padding == 0 and 1 <= deficit // padding <= misses):
        return False
    recent = []
    covered = set()
    returned = hits = loads = transferred = reads = 0
    for entry in evidence['trace'].split(':'):
        pos, _, count = map(int, entry.split(','))
        if count <= 0:
            continue
        reads += 1
        returned += count
        covered.update(range(pos, pos + count))
        for page in range(pos // 4096, (pos + count - 1) // 4096 + 1):
            if page in recent:
                hits += 1
                recent.remove(page)
            else:
                loads += 1
                transferred += min(4096, size - 4096 * page)
            recent = [page] + recent[:3]
    if calls <= 8:
        return (positive, unique, repeated, touches, misses, fetched) == (
            reads, len(covered), returned - len(covered), hits + loads, loads, transferred)
    return (reads <= positive <= reads + calls - 8 and len(covered) <= unique and
            returned - len(covered) <= repeated and hits <= touches - misses and loads <= misses and
            transferred <= fetched and (high > 16384 or misses <= 4))


def check(raw, size, status, verify):
    if status != '0':
        raise ValueError('producer failure')
    lines = raw.splitlines()
    optional = [i for i, line in enumerate(lines) if line.startswith(PREFIX)]
    if not optional:
        verify(raw, size)
        return 'absent'
    if len(optional) != 1 or optional[0] >= len(lines) - 1:
        raise ValueError('duplicate or misplaced result')
    value = lines.pop(optional[0])[len(PREFIX):]
    verify('\n'.join(lines), size)
    evidence = next(line for line in lines if line.startswith('INSTRUMENTATION_RESULT: evidence='))
    fields = dict(item.split('=', 1) for item in evidence.split('evidence=', 1)[1].split(';'))
    if value == 'unavailable':
        return value
    return value if consistent(value, fields, size) else 'inconsistent'


if __name__ == '__main__':
    if len(sys.argv) != 3:
        sys.exit('Expected producer status and timing asset path')
    verify = runpy.run_path(str(Path(__file__).with_name('check_range_playback.py')))['verify']
    try:
        report = check(sys.stdin.read(), Path(sys.argv[2]).stat().st_size, sys.argv[1], verify)
    except (OSError, ValueError):
        sys.exit('Range playback failed')
    print('Range playback passed; accounting=' + report)
