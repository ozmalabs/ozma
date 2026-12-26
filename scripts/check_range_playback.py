"""Private host checker for raw RangeInstrumentation output."""
from pathlib import Path
import re
import sys


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def numbers(text, count):
    fields = text.split(',')
    require(len(fields) == count and all(re.fullmatch('[0-9]{1,19}', v) for v in fields), 'invalid numbers')
    return list(map(int, fields))


def verify(raw, asset_size):
    lines = raw.splitlines()
    require(len(lines) == 3 and lines[-1] == 'INSTRUMENTATION_CODE: -1' and
            'INSTRUMENTATION_RESULT: range=passed' in lines[:2], 'missing success or unexpected output')
    prefix = 'INSTRUMENTATION_RESULT: evidence='
    text = next((v[len(prefix):] for v in lines[:2] if v.startswith(prefix)), '')
    fields = [item.partition('=') for item in text.split(';')]
    require([key for key, _, _ in fields] == 'duration red forward green backward returned last blue size reads trace probe reject stop close'.split(),
            'missing, duplicate or unexpected field')
    d = {key: value for key, _, value in fields}
    require(all(d[k] == 'ok' for k in ('probe', 'stop', 'close')) and re.fullmatch('(io|error),[0-9]{1,4}', d['reject'])
            and 1 <= int(d['reject'].split(',')[1]) <= 4096, 'probe or cleanup failure')
    require(11800 <= numbers(d['duration'], 1)[0] <= 12200, 'duration')
    previous = 1
    for name, channel, low, high, seek, target in [('red', 0, 500, 3500, None, 0),
            ('green', 1, 6200, 7700, 'forward', 6000), ('returned', 0, 2200, 3500, 'backward', 2000),
            ('blue', 2, 9200, 11500, 'last', 9000)]:
        ms, updates, *rgb = numbers(d[name], 5)
        primary = rgb.pop(channel)
        require(low <= ms <= high and previous < updates <= 2147483647 and
                90 <= primary <= 255 and primary >= max(rgb) + 60, name)
        previous = updates
        if seek:
            pos = numbers(d[seek], 1)[0]
            require(abs(pos - target) <= 250 and ms >= pos + 150, seek)
    size, = numbers(d['size'], 1)
    calls, chunks, delivered, low, high, short, eof = numbers(d['reads'], 7)
    require(8 <= size == asset_size <= 65536 and 1 <= calls <= 4096 and low == 0 and
            1 <= high <= size and high <= delivered <= size * calls and 0 <= short + eof <= calls and
            1 <= chunks <= calls * 64 and chunks <= delivered <= 1024 * chunks, 'read bounds')
    trace = d['trace'].split(':')
    require(len(trace) == min(calls, 8), 'trace length')
    total = parts = tails = ends = peak = 0
    first = size
    for triple in trace:
        require(re.fullmatch('[0-9]{1,19},[0-9]{1,10},(-1|[0-9]{1,5})', triple), 'trace syntax')
        pos, requested, count = map(int, triple.split(','))
        expected = 0 if requested == 0 else -1 if pos >= size else min(size - pos, requested)
        require(pos <= 2**63 - 1 and requested <= 2**31 - 1 and count == expected, 'read result')
        if count > 0:
            total += count
            parts += (count + 1023) // 1024
            tails += count < requested
            first = min(first, pos)
            peak = max(peak, pos + count)
        ends += count == -1
    require(total <= delivered and parts <= chunks and tails <= short and ends <= eof and peak <= high, 'trace exceeds totals')
    if calls <= 8:
        require((total, parts, tails, ends, first, peak) == (delivered, chunks, short, eof, low, high), 'trace totals')


if __name__ == '__main__':
    if len(sys.argv) != 3 or sys.argv[1] != '0':
        sys.exit('Expected zero producer status and timing asset path')
    try:
        verify(sys.stdin.read(), Path(sys.argv[2]).stat().st_size)
    except (ValueError, OSError) as error:
        sys.exit(str(error))
    print('Range evidence passed')
