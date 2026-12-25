#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Temporary fake ``ozma-media-native`` used only by the desktop tests.

It mimics the observed stdout/stderr and REPL command surface of the real
Rust CLI closely enough to exercise the Tk app without a controller. It never
contacts the network. The bearer token value from the token file is never
logged; only invocation metadata (argv and whether OZMA_MEDIA_TOKEN leaked
into the child environment) is recorded for assertions.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import sys
import time

CATALOG = [
    {
        "provider": "ozma-local",
        "provider_item_id": "clip1",
        "title": "Synthetic Clip",
        "media_type": "movie",
        "release_year": 2026,
        "media_identity": {
            "work_id": "movie:tmdb:123",
            "edition_id": "ozma-local:clip1",
            "provider_item_id": "clip1",
        },
    },
    {
        "provider": "ozma-local",
        "provider_item_id": "clip2",
        "title": "Synthetic Clip Extended",
        "media_type": "movie",
        "release_year": 2027,
        "media_identity": {
            "work_id": "movie:tmdb:123",
            "edition_id": "ozma-local:extended",
            "provider_item_id": "clip2",
        },
    },
    {
        "provider": "ozma-local",
        "provider_item_id": "clip3",
        "title": "Second Feature",
        "media_type": "movie",
        "release_year": 2020,
        "media_identity": {
            "work_id": "movie:tmdb:456",
            "edition_id": "ozma-local:clip3",
            "provider_item_id": "clip3",
        },
    },
]

DURATION_MS = 8000

TRACKS_BY_OFFER = {
    "offer:clip1": {
        "offer_id": "offer:clip1",
        "source_revision": "r1",
        "container": "mp4",
        "video_codec": "h264",
        "audio_tracks": [
            {
                "stream_index": 1,
                "codec": "aac",
                "language": "eng",
                "channels": 2,
                "channel_layout": "stereo",
                "default": True,
            },
            {
                "stream_index": 2,
                "codec": "aac",
                "language": "jpn",
                "channels": 6,
                "channel_layout": "5.1",
                "default": False,
            },
        ],
        "subtitle_tracks": [
            {
                "stream_index": 3,
                "codec": "subrip",
                "kind": "text",
                "language": "eng",
                "role": "main",
                "forced": False,
                "hearing_impaired": False,
                "hls_burn_in_supported": True,
                "hls_burn_in_reason": None,
            },
            {
                "stream_index": 4,
                "codec": "hdmv_pgs_subtitle",
                "kind": "image",
                "language": "fra",
                "role": "main",
                "forced": False,
                "hearing_impaired": False,
                "hls_burn_in_supported": False,
                "hls_burn_in_reason": "HLS subtitle burn-in requires verified SDR video.",
            },
        ],
    },
    "offer:extended": {
        "offer_id": "offer:extended",
        "source_revision": "r1",
        "container": "mp4",
        "video_codec": "h264",
        "audio_tracks": [
            {
                "stream_index": 1,
                "codec": "aac",
                "language": "eng",
                "channels": 2,
                "channel_layout": "stereo",
                "default": True,
            }
        ],
        "subtitle_tracks": [
            {
                "stream_index": 7,
                "codec": "hdmv_pgs_subtitle",
                "kind": "image",
                "language": "spa",
                "role": "main",
                "forced": False,
                "hearing_impaired": False,
                "hls_burn_in_supported": False,
                "hls_burn_in_reason": "This subtitle format is not supported for HLS burn-in.",
            }
        ],
    },
    "offer:clip3": {
        "offer_id": "offer:clip3",
        "source_revision": "r1",
        "container": "mp4",
        "video_codec": "h264",
        "audio_tracks": [
            {
                "stream_index": 1,
                "codec": "aac",
                "language": "deu",
                "channels": 2,
                "channel_layout": "stereo",
                "default": True,
            }
        ],
        "subtitle_tracks": [],
    },
}


def log_event(event: str, **fields) -> None:
    path = os.environ.get("FAKE_NATIVE_LOG")
    if not path:
        return
    record = {"event": event, **fields}
    with open(path, "a", encoding="utf-8") as handle:
        handle.write(json.dumps(record, sort_keys=True) + "\n")
        handle.flush()


def emit(line: str = "") -> None:
    sys.stdout.write(line + "\n")
    sys.stdout.flush()


def fail(message: str, code: int = 1) -> int:
    sys.stderr.write(f"error: {message}\n")
    sys.stderr.flush()
    return code


def parse_global(argv: list[str]):
    global_args: dict[str, object] = {
        "base_url": "",
        "token_file": None,
        "state_dir": None,
        "destination": "local",
        "mpv": "mpv",
        "headless": False,
        "json": False,
    }
    rest: list[str] = []
    index = 0
    while index < len(argv):
        arg = argv[index]
        if arg == "--":
            rest.extend(argv[index + 1:])
            break
        if arg.startswith("--") and "=" in arg:
            name, value = arg.split("=", 1)
            inline = value
        else:
            name, inline = arg, None
        if name in ("--base-url", "--token-file", "--state-dir", "--destination", "--mpv"):
            if inline is None:
                index += 1
                if index >= len(argv):
                    raise ValueError(f"{name} requires a value")
                inline = argv[index]
            key = name[2:].replace("-", "_")
            global_args[key] = inline
        elif name == "--token-stdin":
            global_args["token_stdin"] = True
        elif name == "--headless":
            global_args["headless"] = True
        elif name == "--json":
            global_args["json"] = True
        elif name in ("-h", "--help"):
            global_args["help"] = True
        else:
            rest.append(arg)
        index += 1
    return global_args, rest


def item_for(work_id: str, edition_id: str | None):
    for item in CATALOG:
        identity = item["media_identity"]
        if identity["work_id"] == work_id and (edition_id is None or identity["edition_id"] == edition_id):
            return item
    return None


def offer_for(item: dict) -> dict:
    identity = item["media_identity"]
    suffix = identity["edition_id"].split(":")[-1]
    return {
        "offer_id": f"offer:{suffix}",
        "work_id": identity["work_id"],
        "edition_id": identity["edition_id"],
        "rendition_id": "h264-180p",
        "provider": item["provider"],
        "provider_item_id": item["provider_item_id"],
        "source_revision": "r1",
        "readiness": "ready",
        "width": 320,
        "height": 180,
        "video_codec": "h264",
    }


def maybe_delay(env_name: str) -> None:
    raw = os.environ.get(env_name)
    if raw:
        try:
            time.sleep(float(raw))
        except ValueError:
            pass


def run_oneshot(global_args: dict, rest: list[str]) -> int:
    command = rest[0] if rest else ""
    tokens = rest[1:]
    if command == "browse":
        maybe_delay("FAKE_NATIVE_CATALOG_DELAY")
        items = [] if os.environ.get("FAKE_NATIVE_BROWSE_EMPTY") == "1" else CATALOG
        emit(json.dumps({"items": items, "next_cursor": None, "snapshot_revision": 1, "principal_scope": "viewer:test"}, indent=2))
        return 0
    if command == "search":
        maybe_delay("FAKE_NATIVE_CATALOG_DELAY")
        if os.environ.get("FAKE_NATIVE_FAIL_SEARCH") == "1":
            return fail("controller returned HTTP 503: search unavailable")
        query_parts = []
        mode = "substring"
        i = 0
        while i < len(tokens):
            if tokens[i] == "--mode":
                mode = tokens[i + 1] if i + 1 < len(tokens) else "substring"
                i += 2
            elif tokens[i] in ("--limit", "--provider", "--cursor"):
                i += 2
            elif tokens[i].startswith("--"):
                return fail(f"unexpected search option '{tokens[i]}'")
            else:
                query_parts.append(tokens[i])
                i += 1
        query = " ".join(query_parts)
        if not query.strip():
            return fail("search requires a query")
        needle = query.lower()
        matches = []
        for item in CATALOG:
            title = item["title"].lower()
            if title.startswith(needle) if mode == "prefix" else needle in title:
                matches.append(item)
        emit(json.dumps({"items": matches, "next_cursor": None, "snapshot_revision": 1, "principal_scope": "viewer:test"}, indent=2))
        return 0
    if command == "select":
        maybe_delay("FAKE_NATIVE_SELECT_DELAY")
        work_id = None
        edition = None
        i = 0
        while i < len(tokens):
            if tokens[i] == "--edition":
                if i + 1 >= len(tokens):
                    return fail("--edition requires a value")
                edition = tokens[i + 1]
                i += 2
            elif tokens[i] in ("--min-width", "--min-height"):
                i += 2
            elif tokens[i].startswith("--"):
                return fail(f"unexpected select option '{tokens[i]}'")
            else:
                if work_id is not None:
                    return fail("select accepts one work_id")
                work_id = tokens[i]
                i += 1
        if not work_id:
            return fail("select requires a work_id")
        item = item_for(work_id, edition)
        if item is None:
            return fail("No ready authorized media offer matches this request")
        offer = offer_for(item)
        if os.environ.get("FAKE_NATIVE_SELECT_MISMATCH") == "1":
            offer["edition_id"] = "wrong:edition"
        log_event("select", work_id=work_id, edition_id=edition, offer_id=offer["offer_id"])
        emit(
            json.dumps(
                {
                    "offer": offer,
                    "content_url": f"/api/v1/media/offers/{offer['offer_id']}/content",
                    "readiness": "ready",
                    "expected_wait_ms": 0,
                },
                indent=2,
            )
        )
        return 0
    if command == "tracks":
        offer_id = tokens[0] if tokens else None
        if not offer_id:
            return fail("tracks requires an offer_id")
        if len(tokens) > 1:
            return fail("tracks accepts one offer_id")
        delay_offer = os.environ.get("FAKE_NATIVE_TRACKS_DELAY_OFFER")
        if not delay_offer or delay_offer == offer_id:
            maybe_delay("FAKE_NATIVE_TRACKS_DELAY")
        if os.environ.get("FAKE_NATIVE_FAIL_TRACKS") == "1":
            return fail("controller returned HTTP 404: Verified media tracks are unavailable")
        tracks = TRACKS_BY_OFFER.get(offer_id)
        if tracks is None:
            return fail("controller returned HTTP 404: Ready media offer is unavailable")
        log_event("tracks", offer_id=offer_id)
        emit(json.dumps(tracks, indent=2))
        return 0
    return fail(f"fake native does not implement one-shot command '{command}'")


class FakePlayer:
    def __init__(self) -> None:
        self.session: dict | None = None
        self.generation = 0

    def status_lines(self) -> list[str]:
        s = self.session
        assert s is not None
        lines = [
            f"state: {s['state']}",
            f"position_ms: {s['position_ms']} duration_ms: {s['duration_ms']}",
            f"media: offer_id={s['offer_id']} work_id={s['work_id']} edition_id={s['edition_id']} source={s['source']}",
            f"transport: encoder_id={s['encoder_id']} destination_id={s['destination_id']} audio_device=- owner_id=fake-owner mpv_pid=12345",
            f"lease: {s['lease_state']} generation={s['lease_generation']} next_sequence={s['lease_next_sequence']} server_state={s['lease_server_state']} session={s['lease_session']} error={s['lease_error']}",
            f"intent: {s['intent_name']} ({s['intent_state']}) generation={s['intent_generation']} sequence={s['intent_sequence']} bound={'true' if s['intent_bound'] else 'false'}",
        ]
        if s.get("hls_session_id"):
            lines.append(f"hls_session_id: {s['hls_session_id']}")
        return lines

    def crash_if_requested(self, command: str) -> None:
        crash_on = os.environ.get("FAKE_NATIVE_CRASH_ON")
        control = os.environ.get("FAKE_NATIVE_CONTROL_FILE")
        if control:
            path = Path(control)
            if path.exists():
                try:
                    crash_on = json.loads(path.read_text(encoding="utf-8")).get("crash_on", crash_on)
                except (OSError, ValueError):
                    pass
        if crash_on == command:
            sys.stderr.write("fake native simulated crash\n")
            sys.stderr.flush()
            os._exit(3)

    def handle(self, tokens: list[str]) -> bool:
        command = tokens[0]
        args = tokens[1:]
        self.crash_if_requested(command)
        if command in ("quit", "exit"):
            if self.session and self.session["lease_state"] == "active":
                log_event("teardown", reason="quit")
            log_event("quit")
            return False
        if command == "help":
            emit("fake help")
            return True
        if command == "play":
            if os.environ.get("FAKE_NATIVE_FAIL_PLAY") == "1":
                emit("error: playback lease conflict: another owner session is active")
                return True
            work_id = None
            edition = None
            start_ms = 0
            no_resume = False
            hls = False
            destination = "local"
            audio = None
            subtitle = None
            i = 0
            while i < len(args):
                if args[i] == "--edition":
                    edition = args[i + 1] if i + 1 < len(args) else None
                    i += 2
                elif args[i] == "--start":
                    start_ms = int(round(float(args[i + 1]) * 1000))
                    i += 2
                elif args[i] == "--destination":
                    destination = args[i + 1]
                    i += 2
                elif args[i] in ("--audio", "--subtitle"):
                    option = args[i]
                    if i + 1 >= len(args):
                        emit(f"error: {option} requires a stream index integer")
                        return True
                    try:
                        value = int(args[i + 1])
                    except ValueError:
                        emit(f"error: {option} requires a stream index integer")
                        return True
                    if option == "--audio":
                        audio = value
                    else:
                        subtitle = value
                    i += 2
                elif args[i] == "--no-resume":
                    no_resume = True
                    i += 1
                elif args[i] in ("--resume", "--hls"):
                    hls = hls or args[i] == "--hls"
                    i += 1
                elif args[i].startswith("--"):
                    emit(f"error: unexpected play option '{args[i]}'")
                    return True
                else:
                    work_id = args[i]
                    i += 1
            if not work_id:
                emit("error: play requires a work_id")
                return True
            item = item_for(work_id, edition)
            if item is None:
                emit("error: No ready authorized media offer matches this request")
                return True
            if self.session and self.session["lease_state"] == "active":
                log_event("teardown", reason="replace")
            offer = offer_for(item)
            identity = item["media_identity"]
            self.generation += 1
            gen = self.generation
            self.session = {
                "state": "playing",
                "position_ms": start_ms,
                "duration_ms": DURATION_MS,
                "offer_id": offer["offer_id"],
                "work_id": identity["work_id"],
                "edition_id": identity["edition_id"],
                "source": item["provider_item_id"],
                "encoder_id": "fake-hls-1" if hls else "direct",
                "hls_session_id": "fake-hls-1" if hls else None,
                "destination_id": destination,
                "lease_state": "active",
                "lease_generation": 1,
                "lease_next_sequence": 2,
                "lease_server_state": "playing",
                "lease_session": f"lease-{gen}",
                "lease_error": "-",
                "intent_name": "playing",
                "intent_state": 2,
                "intent_generation": gen,
                "intent_sequence": 1,
                "intent_bound": True,
            }
            log_event(
                "play",
                work_id=work_id,
                edition_id=edition,
                no_resume=no_resume,
                start_ms=start_ms,
                hls=hls,
                audio=audio,
                subtitle=subtitle,
                destination=destination,
            )
            emit(f"selected offer_id={offer['offer_id']} work_id={identity['work_id']} edition_id={identity['edition_id']}")
            if not no_resume and start_ms == 0:
                emit("resume: position_ms=0 source=none")
            emit(
                f"playing offer_id={offer['offer_id']} encoder_id={'fake-hls-1' if hls else 'direct'} "
                f"destination_id={destination} lease_session=lease-{gen} lease_generation=1"
            )
            for line in self.status_lines():
                emit(line)
            return True
        if command in ("pause", "resume", "seek", "stop"):
            if self.session is None:
                emit("error: no active playback session")
                return True
            s = self.session
            if command == "pause":
                if s["state"] == "playing":
                    s["state"] = "paused"
                    s["intent_name"] = "paused"
                    s["intent_state"] = 3
                    s["intent_sequence"] += 1
                    s["lease_server_state"] = "paused"
                elif s["state"] != "paused":
                    emit(f"error: no active playback session (state: {s['state']})")
                    return True
                log_event("pause", position_ms=s["position_ms"])
                emit(f"state: paused position_ms: {s['position_ms']}")
                return True
            if command == "resume":
                if s["state"] == "playing":
                    pass
                elif s["state"] == "paused":
                    s["state"] = "playing"
                    s["intent_name"] = "playing"
                    s["intent_state"] = 2
                    s["intent_sequence"] += 1
                    s["lease_server_state"] = "playing"
                else:
                    emit(f"error: no active playback session (state: {s['state']})")
                    return True
                log_event("resume", position_ms=s["position_ms"])
                emit(f"state: playing position_ms: {s['position_ms']}")
                return True
            if command == "seek":
                try:
                    seconds = float(args[0])
                except (IndexError, ValueError):
                    emit("error: seek position must be a number of seconds")
                    return True
                if seconds < 0:
                    emit("error: seek position must be a non-negative number")
                    return True
                target = int(round(seconds * 1000))
                target = max(0, min(DURATION_MS, target))
                s["position_ms"] = target
                log_event("seek", requested_ms=int(round(seconds * 1000)), position_ms=target)
                emit(f"seeked position_ms: {target} state: {s['state']}")
                return True
            if command == "stop":
                s["state"] = "closed"
                s["lease_state"] = "closed"
                s["lease_server_state"] = "closed"
                s["intent_bound"] = False
                log_event("stop", position_ms=s["position_ms"])
                emit(f"stopped position_ms: {s['position_ms']} state: closed lease: closed")
                return True
        if command == "status":
            if self.session is None:
                emit("state: idle")
                return True
            s = self.session
            if s["state"] == "playing":
                s["position_ms"] = min(DURATION_MS, s["position_ms"] + 500)
            for line in self.status_lines():
                emit(line)
            return True
        if command in ("wait", "sleep"):
            ms = int(args[0]) if args else 0
            time.sleep(min(ms, 5000) / 1000.0)
            if self.session is None:
                emit("state: idle")
            else:
                s = self.session
                emit(
                    f"state: {s['state']} position_ms: {s['position_ms']} "
                    f"duration_ms: {s['duration_ms']} lease: {s['lease_state']}"
                )
            return True
        emit(f"error: unknown command '{command}' (type help)")
        return True


def run_repl(global_args: dict) -> int:
    player = FakePlayer()
    for line in sys.stdin:
        tokens = line.split()
        if not tokens:
            continue
        if not player.handle(tokens):
            return 0
    if player.session and player.session["lease_state"] == "active":
        log_event("teardown", reason="eof")
    return 0


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    try:
        sys.stdout.reconfigure(line_buffering=True)
        sys.stderr.reconfigure(line_buffering=True)
    except (AttributeError, ValueError):
        pass
    try:
        global_args, rest = parse_global(argv)
    except ValueError as exc:
        return fail(str(exc), 2)
    if global_args.get("help"):
        emit("fake ozma-media-native help")
        return 0
    token_file = global_args.get("token_file")
    if token_file:
        path = Path(str(token_file))
        if not path.is_file():
            return fail("cannot read credential file", 2)
        # Native reads the credential file; the fake validates it is readable
        # but never logs or emits its contents.
        if not path.read_text(encoding="utf-8").strip():
            return fail("credential file is empty", 2)
    log_event(
        "invoke",
        argv=argv,
        has_token_env="OZMA_MEDIA_TOKEN" in os.environ,
        token_file=token_file,
        base_url=global_args.get("base_url"),
        cwd=os.getcwd(),
    )
    maybe_delay("FAKE_NATIVE_INVOKE_DELAY")
    command = rest[0] if rest else "repl"
    if command == "repl":
        return run_repl(global_args)
    if command in ("browse", "search", "select", "tracks"):
        return run_oneshot(global_args, rest)
    return fail(f"unknown command '{command}'", 2)


if __name__ == "__main__":
    raise SystemExit(main())
