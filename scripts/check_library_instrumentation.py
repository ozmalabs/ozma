#!/usr/bin/env python3
"""Check one LibraryInstrumentation `am instrument -w` transcript from stdin."""

import argparse
import re
import sys


def verify_video(value: bytes) -> None:
    match = re.fullmatch(
        rb'duration=(\d+);red=(\d+(?:,\d+){4});pause=(\d+,\d+,\d+);seek=(\d+);'
        rb'green=(\d+(?:,\d+){4});blue=(\d+(?:,\d+){4});stop=ok;release=ok', value)
    if not match:
        raise ValueError('malformed video evidence')
    duration, red, pause, seek, green, blue = match.groups()
    seek_ms = int(seek)
    if not (11800 <= int(duration) <= 12200 and 5750 <= seek_ms <= 6250):
        raise ValueError('unexpected duration or seek position')
    last_updates = 1
    for channel, (sample, low, high) in enumerate((
        (red, 500, 3500), (green, max(6200, seek_ms + 150), 7700), (blue, 8300, 11500),
    )):
        ms, updates, *rgb = map(int, sample.split(b','))
        dominant = rgb.pop(channel)
        if not (low <= ms <= high and updates > last_updates
                and 90 <= dominant <= 255 and dominant >= max(rgb) + 60):
            raise ValueError('invalid frame timing, update count or color')
        last_updates = updates
    paused, held, elapsed = map(int, pause.split(b','))
    if not (int(red.split(b',')[0]) <= paused <= 3950 and elapsed >= 600 and abs(held - paused) <= 120):
        raise ValueError('pause was not stable')


def verify(output: bytes, exit_code: int, *, video: bool = False) -> None:
    """Require a completed producer and exactly the harness's final bundle and code."""
    if exit_code != 0:
        raise ValueError(f"instrumentation command exited with status {exit_code}")

    pending = {b'video', b'evidence'} if video else {b"360dp", b"840dp"}
    finished = False
    for number, line in enumerate(output.replace(b"\r\n", b"\n").split(b"\n"), 1):
        if not line:
            continue
        if finished:
            raise ValueError(f"unexpected output after finish at line {number}")
        if line == b"INSTRUMENTATION_CODE: -1":  # Activity.RESULT_OK
            if pending:
                missing = ", ".join(key.decode("ascii") for key in sorted(pending))
                raise ValueError(f"missing viewport success: {missing}")
            finished = True
            continue
        if line.startswith(b"INSTRUMENTATION_CODE:"):
            raise ValueError(f"expected finish code -1 at line {number}")
        if not line.startswith(b"INSTRUMENTATION_RESULT: "):
            raise ValueError(f"unexpected instrumentation output at line {number}")
        key, _, value = line.removeprefix(b"INSTRUMENTATION_RESULT: ").partition(b"=")
        if key not in pending:
            raise ValueError(f"duplicate or unknown result at line {number}")
        if key == b'evidence':
            verify_video(value)
        elif value != b'passed':
            raise ValueError(f"failed result at line {number}")
        pending.remove(key)
    if not finished:
        raise ValueError("missing final INSTRUMENTATION_CODE: -1")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--exit-code", required=True, type=int,
        help="exit status of the bounded instrumentation command",
    )
    parser.add_argument('--video', action='store_true')
    args = parser.parse_args()
    try:
        verify(sys.stdin.buffer.read(), args.exit_code, video=args.video)
    except ValueError as error:
        print(f"LibraryInstrumentation: {error}", file=sys.stderr)
        return 1
    print('VideoInstrumentation: decoded frames and controls passed' if args.video else
          'LibraryInstrumentation: 360dp and 840dp passed; finish code -1')
    return 0


if __name__ == "__main__":
    sys.exit(main())
