"""Verify cached playback against the same-run range replay."""
from pathlib import Path
import re
import runpy
import sys

PREFIX = 'INSTRUMENTATION_RESULT: cache='
ACTUAL = re.compile(r'v1;checked=([0-9]{1,4}),([0-9]{1,9});actual=4096,4,([0-9]{1,5}),([0-9]{1,5}),([0-9]{1,9});'
                    r'hits=([0-9]{1,5});evictions=([0-9]{1,5});peak=([1-4]);resident=0')


def check(raw, size, status, scripts=Path(__file__).resolve().parent):
    lines = raw.splitlines()
    cache = [i for i, line in enumerate(lines) if line.startswith(PREFIX)]
    if len(lines) != 5 or len(cache) != 1 or cache[0] == 4 or size <= 16384:
        raise ValueError('missing or unexpected cache evidence')
    match = ACTUAL.fullmatch(lines.pop(cache[0])[len(PREFIX):])
    if not match:
        raise ValueError('malformed cache counters')
    playback = runpy.run_path(str(scripts / 'check_range_playback.py'))
    accounting = runpy.run_path(str(scripts / 'check_range_accounting.py'))
    value = accounting['check']('\n'.join(lines), size, status, playback['verify'])
    replay = accounting['FORMAT'].fullmatch(value)
    if not replay:
        raise ValueError('missing or inconsistent same-run replay')
    positive, unique, repeated, touches, fetches, fetched = map(int, replay.groups())
    checked, delivered, actual, loads, copied, hits, evictions, peak = map(int, match.groups())
    if (checked, delivered, actual, loads, copied) != (positive, unique + repeated, touches, fetches, fetched):
        raise ValueError('cache counters disagree with replay')
    if hits != touches - fetches or peak != min(4, fetches) or evictions != fetches - peak:
        raise ValueError('invalid cache occupancy or eviction counts')
    return f'checked={checked} bytes={delivered} hits={hits} fetches={fetches} fetchedBytes={fetched} evictions={evictions}'


if __name__ == '__main__':
    if len(sys.argv) != 3:
        sys.exit('Expected producer status and timing asset path')
    try:
        result = check(sys.stdin.read(), Path(sys.argv[2]).stat().st_size, sys.argv[1])
    except (ValueError, OSError) as error:
        sys.exit(str(error))
    print('Page cache playback passed:', result)
