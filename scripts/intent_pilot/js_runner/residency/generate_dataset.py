#!/usr/bin/env python3
"""Deterministic synthetic dataset builder for the J7-J9 residency experiment.

650 turns, each exactly 1000 lines of generated code (~55 KiB/turn, ~35 MiB
total). No real or third-party transcript content is used.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
from pathlib import Path

TURNS = 650
LINES_PER_TURN = 1000


def generate_turn(turn: int) -> str:
    marker = f"{turn:04d}"
    lines = []
    for line_index in range(LINES_PER_TURN):
        line_no = f"{line_index:04d}"
        pattern = line_index % 8
        if pattern == 0:
            line = f"// turn {marker} synthetic 1000-line code unit line {line_no}"
        elif pattern == 1:
            line = (
                f"export function unit_{marker}_{line_no}"
                "(state: SessionState, input: string): string {"
            )
        elif pattern == 2:
            line = f'  const marker = "TURN-{marker}-LINE-{line_no}";'
        elif pattern == 3:
            line = "  if (input.length > state.limit) { state.limit = input.length; }"
        elif pattern == 4:
            line = (
                f'  const note = marker + ":" + input.length + ":" + '
                f'state.turns + "-{line_no}";'
            )
        elif pattern == 5:
            line = "  state.turns += 1; state.history.push(note);"
        elif pattern == 6:
            line = '  return note + ":" + state.checksum().toString(16);'
        else:
            line = f"}} // end unit_{marker}_{line_no}"
        lines.append(line)
    return "\n".join(lines) + "\n"


def generate_input(input_path: Path) -> None:
    with input_path.open("w", encoding="utf-8", newline="\n") as stream:
        for turn in range(TURNS):
            record = {
                "role": "user" if turn % 2 == 0 else "assistant",
                "text": generate_turn(turn),
            }
            stream.write(
                json.dumps(record, ensure_ascii=True, separators=(",", ":")) + "\n"
            )


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def build_transcript(session_store: Path, input_path: Path, transcript: Path) -> dict:
    builder = session_store / "target" / "release" / "session-store-build"
    if not builder.is_file():
        raise FileNotFoundError(
            f"session_store builder not found at {builder}; build the sibling crate first"
        )
    completed = subprocess.run(
        [str(builder), str(input_path), str(transcript)],
        check=True,
        capture_output=True,
        text=True,
    )
    summary = json.loads(completed.stdout.strip().splitlines()[-1])
    actual_sha = sha256_file(transcript)
    if summary["records"] != TURNS:
        raise RuntimeError(f"expected {TURNS} records, got {summary['records']}")
    if summary["sha256"] != actual_sha:
        raise RuntimeError("builder sha256 does not match transcript-file sha256")
    return summary


def create_dataset(session_store: Path, work_dir: Path) -> dict:
    work_dir.mkdir(parents=True, exist_ok=True)
    input_path = work_dir / "turns.jsonl"
    transcript = work_dir / "turns.transcript"
    generate_input(input_path)
    summary = build_transcript(session_store, input_path, transcript)
    # All generated content is ASCII, so payload bytes equal text characters.
    payload_bytes = 0
    with input_path.open("r", encoding="utf-8") as stream:
        for line in stream:
            payload_bytes += len(json.loads(line)["text"].encode("utf-8"))
    return {
        "turns": TURNS,
        "lines_per_turn": LINES_PER_TURN,
        "payload_bytes": payload_bytes,
        "input_bytes": input_path.stat().st_size,
        "input_sha256": sha256_file(input_path),
        "transcript_bytes": transcript.stat().st_size,
        "transcript_mib": round(transcript.stat().st_size / (1024 * 1024), 3),
        "transcript_sha256": summary["sha256"],
        "records": summary["records"],
        "generation": summary["generation"],
        "integrity": summary["integrity"],
        "input_path": str(input_path),
        "transcript_path": str(transcript),
    }


def main() -> int:
    root = Path(__file__).resolve().parent
    session_store = root.parent.parent / "claude_bench" / "acquire" / "session_store"
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--session-store", type=Path, default=session_store)
    parser.add_argument("--work-dir", type=Path, required=True)
    args = parser.parse_args()
    info = create_dataset(args.session_store, args.work_dir)
    print(json.dumps(info, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
