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


def verify_audio(value: bytes) -> None:
    match = re.fullmatch(
        rb'duration=(\d+);eng=(\d+);fra=(\d+);default=(\d+,\d+,\d+);switch=(\d+,\d+,\d+);'
        rb'seek=(\d+,\d+,\d+);back=(\d+,\d+,\d+);stop=ok;release=ok', value)
    if not match:
        raise ValueError('malformed audio evidence')
    duration, english, french = map(int, match.groups()[:3])
    if not 11800 <= duration <= 12200 or english == french:
        raise ValueError('unexpected duration or duplicate audio track')
    previous = 0
    for stage, (span, expected) in enumerate(zip(match.groups()[3:], (english, french, french, english))):
        track, start, end = map(int, span.split(b','))
        if track != expected or start < previous or not start + 300 <= end < duration:
            raise ValueError('invalid track selection or playback interval')
        if (stage == 1 and end >= 5000) or (stage == 2 and not 5750 <= start <= 6250):
            raise ValueError('unexpected audio seek timeline')
        previous = end


def verify_subtitle(value: bytes) -> None:
    match = re.fullmatch(
        rb'track=\d+;first=(\d+),(\d+),(\d+),R;second=(\d+),(\d+),(\d+),G;'
        rb'clear=(\d+),0,0,G;disabled=(\d+),0,0,B;stop=ok;release=ok', value)
    if not match:
        raise ValueError('malformed subtitle evidence or uncleared caption')
    first, pixels, width, second, pixels2, width2, clear, disabled = map(int, match.groups())
    if not (1250 <= first <= 3250 and 4350 <= second <= 5750
            and second + 200 <= clear <= 7250 and 9000 <= disabled <= 11000):
        raise ValueError('unexpected subtitle timing')
    if min(pixels, pixels2) < 40 or width < 15 or width2 * 2 <= width * 3:
        raise ValueError('missing or unchanged subtitle glyphs')

def verify_lifecycle(value: bytes) -> None:
    frame = rb'(\d+(?:,\d+){4})'
    match = re.fullmatch(
        rb'before=' + frame + rb';pause=(\d+,\d+,\d+);return=' + frame +
        rb';restore=(\d+,\d+,\d+,\d+);resumed=' + frame + rb';green=' + frame +
        rb';blue=' + frame + rb';stop=ok;release=ok', value)
    if not match:
        raise ValueError('malformed lifecycle evidence')
    before, pause, returned, restore, resumed, green, blue = (
        list(map(int, sample.split(b','))) for sample in match.groups())
    paused, held, elapsed = pause
    saved, restored, seek, playing = restore
    for sample, channel in ((before, 0), (returned, 0), (resumed, 0), (green, 1), (blue, 2)):
        _, updates, *rgb = sample
        primary = rgb.pop(channel)
        if updates < 2 or not 90 <= primary <= 255 or primary < max(rgb) + 60:
            raise ValueError('invalid lifecycle frame')
    if not (500 <= before[0] <= 3500 and before[0] <= paused <= 3950 and
            elapsed >= 600 and abs(held - paused) <= 120 and held + 150 <= returned[0] <= 3500 and
            returned[1] > before[1] and returned[0] <= saved <= 3950 and saved == restored and
            max(abs(saved - seek), abs(saved - playing), abs(playing - seek)) <= 250 and
            max(playing, seek) + 150 <= resumed[0] <= 3900 and 6200 <= green[0] <= 7700 and
            8300 <= blue[0] <= 11500 and resumed[1] < green[1] < blue[1]):
        raise ValueError('invalid background pause or recreation timeline')

def verify_pcm(value: bytes) -> None:
    track = rb'(\d{1,9},(?:s16|f32)(?:,\d{1,4}){6})'
    match = re.fullmatch(rb'rate=48000;channels=1;skip=4800;samples=24000;eng=' + track +
                         rb';fra=' + track + rb';release=ok', value)
    if not match:
        raise ValueError('malformed PCM evidence')
    indices = set()
    for expected, sample in zip((440, 880), match.groups()):
        index, _, *numbers = sample.split(b',')
        indices.add(int(index))
        packets, buffers, hz, rms, low, high = map(int, numbers)
        target, other = (low, high) if expected == 440 else (high, low)
        if not (1 <= packets <= 96 and 1 <= buffers <= 96 and abs(hz - expected) <= 4
                and 40 <= rms <= 160 and 900 <= target <= 1000 and other <= 10):
            raise ValueError('invalid decoded PCM window')
    if len(indices) != 2:
        raise ValueError('duplicate PCM track')

def verify(output: bytes, exit_code: int, *, video: bool = False, audio: bool = False,
           subtitle: bool = False, lifecycle: bool = False, pcm: bool = False) -> None:
    """Require a completed producer and exactly the harness's final bundle and code."""
    if exit_code != 0:
        raise ValueError(f"instrumentation command exited with status {exit_code}")

    pending = {b'video', b'evidence'} if video else {b"360dp", b"840dp"}
    if audio:
        pending = {b'audio', b'evidence'}
    if subtitle:
        pending = {b'subtitle', b'evidence'}
    if lifecycle:
        pending = {b'lifecycle', b'evidence'}
    if pcm:
        pending = {b'pcm', b'evidence'}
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
            if pcm:
                verify_pcm(value)
            elif lifecycle:
                verify_lifecycle(value)
            elif subtitle:
                verify_subtitle(value)
            elif audio:
                verify_audio(value)
            else:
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
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--video', action='store_true')
    mode.add_argument('--audio', action='store_true')
    mode.add_argument('--subtitle', action='store_true')
    mode.add_argument('--lifecycle', action='store_true')
    mode.add_argument('--pcm', action='store_true')
    args = parser.parse_args()
    try:
        verify(sys.stdin.buffer.read(), args.exit_code, video=args.video, audio=args.audio,
               subtitle=args.subtitle, lifecycle=args.lifecycle, pcm=args.pcm)
    except ValueError as error:
        print(f"LibraryInstrumentation: {error}", file=sys.stderr)
        return 1
    print('PcmInstrumentation: decoded both AAC tones' if args.pcm else
          'LifecycleInstrumentation: background pause and recreation passed' if args.lifecycle else
          'SubtitleInstrumentation: visible cues and deselection passed' if args.subtitle else
          'AudioInstrumentation: track selection and seek passed' if args.audio else
          'VideoInstrumentation: decoded frames and controls passed' if args.video else
          'LibraryInstrumentation: 360dp and 840dp passed; finish code -1')
    return 0


if __name__ == "__main__":
    sys.exit(main())
