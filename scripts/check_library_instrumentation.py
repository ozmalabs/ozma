#!/usr/bin/env python3
"""Check one LibraryInstrumentation `am instrument -w` transcript from stdin."""

import argparse
import sys


def verify(output: bytes, exit_code: int) -> None:
    """Require a completed producer and exactly the harness's final bundle and code."""
    if exit_code != 0:
        raise ValueError(f"instrumentation command exited with status {exit_code}")

    pending = {b"360dp", b"840dp"}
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
        if key not in pending or value != b"passed":
            raise ValueError(f"failed, duplicate or unknown viewport result at line {number}")
        pending.remove(key)
    if not finished:
        raise ValueError("missing final INSTRUMENTATION_CODE: -1")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--exit-code", required=True, type=int,
        help="exit status of the bounded instrumentation command",
    )
    args = parser.parse_args()
    try:
        verify(sys.stdin.buffer.read(), args.exit_code)
    except ValueError as error:
        print(f"LibraryInstrumentation: {error}", file=sys.stderr)
        return 1
    print("LibraryInstrumentation: 360dp and 840dp passed; finish code -1")
    return 0


if __name__ == "__main__":
    sys.exit(main())
