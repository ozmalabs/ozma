"""Differential probe for the canonical node-pilot JSONL contract.

Generates independent valid workloads, checks that the Node.js and Rust
workers produce byte-identical stdout through ordinary subprocess pipes, and
checks the component_contract CLI accepts those workloads while rejecting
duplicate, noncanonical, unknown, out-of-order, and out-of-bounds controls.
"""

import argparse
import hashlib
import json
import os
import random
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
NODE_PILOT = HERE / "node_pilot"
WORKER_JS = NODE_PILOT / "worker.js"
RUST_WORKER_SOURCE = NODE_PILOT / "rust_worker.rs"
RUST_WORKER_BINARY = NODE_PILOT / "build" / "node_pilot_rust_worker"

SAFE_MIN = -9007199254740991
SAFE_MAX = 9007199254740991
MAX_INPUT_BYTES = 1024 * 1024
MAX_LINE_BYTES = 512
MAX_LINES = 4096

KEYS = [
    "a", "Z", "0", "_", ".", "-", "k.01-a", "A_b-C9",
    "k" * 32, "key_02", "key-03", "key.04",
]
INTERESTING_VALUES = [
    SAFE_MIN, SAFE_MAX, -1, 0, 1, -1000000, 1000000,
]

MINIMAL_EXAMPLE = b'{"op":"shutdown"}\n'
FULL_EXAMPLE = (
    b'{"op":"ready"}\n'
    b'{"op":"snapshot"}\n'
    b'{"op":"add","key":"k.01-a","seq":1,"value":-9007199254740991}\n'
    b'{"op":"set","key":"k.01-a","seq":2,"value":9007199254740991}\n'
    b'{"op":"get","key":"k.01-a"}\n'
    b'{"op":"del","key":"k.01-a","seq":3}\n'
    b'{"op":"get","key":"k.01-a"}\n'
    b'{"op":"shutdown"}\n'
)


def quote(text):
    return json.dumps(text, separators=(",", ":"), ensure_ascii=True)


def line_ready():
    return '{"op":"ready"}'


def line_snapshot():
    return '{"op":"snapshot"}'


def line_get(key):
    return f'{{"op":"get","key":{quote(key)}}}'


def line_del(key, seq):
    return f'{{"op":"del","key":{quote(key)},"seq":{seq}}}'


def line_put(op, key, seq, value):
    return (
        f'{{"op":{quote(op)},"key":{quote(key)},"seq":{seq},"value":{value}}}'
    )


def generate_workload(seed, target_ops):
    """Build a canonical, state-valid workload without reusing measure.py."""
    rng = random.Random(seed)
    rows = {}
    seq = 0
    lines = []
    counts = {}

    def record(op, line):
        lines.append(line)
        counts[op] = counts.get(op, 0) + 1

    def choose_value():
        if rng.random() < 0.4:
            return rng.choice(INTERESTING_VALUES)
        return rng.randint(-1000000, 1000000)

    def add_op():
        nonlocal seq
        absent = [key for key in KEYS if key not in rows]
        if not absent:
            return False
        key = rng.choice(absent)
        seq += 1
        rows[key] = 1
        record("add", line_put("add", key, seq, choose_value()))
        return True

    def set_op():
        nonlocal seq
        if not rows:
            return add_op()
        key = rng.choice(sorted(rows))
        seq += 1
        rows[key] += 1
        record("set", line_put("set", key, seq, choose_value()))
        return True

    def del_op():
        nonlocal seq
        if not rows:
            return add_op()
        key = rng.choice(sorted(rows))
        seq += 1
        del rows[key]
        record("del", line_del(key, seq))
        return True

    for _ in range(4):
        add_op()

    while len(lines) < target_ops:
        roll = rng.random()
        if roll < 0.28:
            if not add_op():
                set_op()
        elif roll < 0.50:
            set_op()
        elif roll < 0.65:
            if not del_op():
                add_op()
        elif roll < 0.80:
            if rows and rng.random() < 0.7:
                key = rng.choice(sorted(rows))
            else:
                absent = [key for key in KEYS if key not in rows]
                key = rng.choice(absent) if absent else "missing.key"
            record("get", line_get(key))
        elif roll < 0.92:
            record("snapshot", line_snapshot())
        else:
            record("ready", line_ready())

    if len(lines) + 1 > MAX_LINES:
        raise RuntimeError("generated workload exceeds line budget")
    record("shutdown", '{"op":"shutdown"}')
    payload = ("\n".join(lines) + "\n").encode("ascii")
    if len(payload) > MAX_INPUT_BYTES:
        raise RuntimeError("generated workload exceeds byte budget")
    return payload, counts


def negative_cases():
    add = b'{"op":"add","key":"k","seq":1,"value":1}\n'
    cases = [
        ("empty", b""),
        ("active_keys", b''.join((line_put('add', str(i), i, 1) + '\n').encode()
                                 for i in range(1, 34)) + MINIMAL_EXAMPLE),
        ("missing_shutdown", b'{"op":"ready"}\n'),
        ("shutdown_not_last", b'{"op":"shutdown"}\n{"op":"snapshot"}\n'),
        ("duplicate_shutdown", b'{"op":"shutdown"}\n{"op":"shutdown"}\n'),
        ("duplicate_field", b'{"op":"get","op":"get","key":"k"}\n{"op":"shutdown"}\n'),
        ("whitespace", b'{ "op":"shutdown"}\n'),
        ("trailing_space", b'{"op":"shutdown"} \n'),
        ("field_order", b'{"key":"k","op":"get"}\n{"op":"shutdown"}\n'),
        ("unknown_op", b'{"op":"merge","key":"k"}\n{"op":"shutdown"}\n'),
        ("unknown_field", b'{"op":"get","key":"k","x":1}\n{"op":"shutdown"}\n'),
        ("missing_field", b'{"op":"add","key":"k","seq":1}\n{"op":"shutdown"}\n'),
        ("bad_key_char", b'{"op":"get","key":"bad key"}\n{"op":"shutdown"}\n'),
        ("empty_key", b'{"op":"get","key":""}\n{"op":"shutdown"}\n'),
        ("key_too_long", b'{"op":"get","key":"' + b"a" * 33 + b'"}\n{"op":"shutdown"}\n'),
        ("bad_json", b'{"op":"get","key":\n{"op":"shutdown"}\n'),
        ("leading_zero", b'{"op":"add","key":"k","seq":01,"value":1}\n{"op":"shutdown"}\n'),
        ("negative_zero", b'{"op":"add","key":"k","seq":1,"value":-0}\n{"op":"shutdown"}\n'),
        ("float_value", b'{"op":"add","key":"k","seq":1,"value":1.0}\n{"op":"shutdown"}\n'),
        ("escaped_key", b'{"op":"get","key":"\\u006b"}\n{"op":"shutdown"}\n'),
        ("crlf", b'{"op":"shutdown"}\r\n'),
        ("no_final_lf", b'{"op":"shutdown"}'),
        ("empty_line", b'{"op":"shutdown"}\n\n'),
        ("seq_mismatch", b'{"op":"add","key":"k","seq":2,"value":1}\n{"op":"shutdown"}\n'),
        ("duplicate_add", add + b'{"op":"add","key":"k","seq":2,"value":2}\n{"op":"shutdown"}\n'),
        ("missing_set", b'{"op":"set","key":"k","seq":1,"value":2}\n{"op":"shutdown"}\n'),
        ("missing_del", b'{"op":"del","key":"k","seq":1}\n{"op":"shutdown"}\n'),
        ("value_overflow", b'{"op":"add","key":"k","seq":1,"value":9007199254740992}\n{"op":"shutdown"}\n'),
        ("line_too_long", b'{"op":"get","key":"' + b"a" * (MAX_LINE_BYTES + 10) + b'"}\n{"op":"shutdown"}\n'),
        ("input_too_large", b"x" * (MAX_INPUT_BYTES + 1)),
    ]
    return cases


def run_process(cmd, payload, timeout=30):
    proc = subprocess.run(
        cmd,
        input=payload,
        capture_output=True,
        check=False,
        timeout=timeout,
    )
    return proc


def resolve_validator(path):
    if path is not None:
        return [str(path)], None
    env = os.environ.get("COMPONENT_CONTRACT")
    if env:
        return [env], None
    found = shutil.which("component_contract")
    if found:
        return [found], None
    repo = HERE.parents[2]
    for profile in ("release", "debug"):
        candidate = repo / "ocelot" / "runners" / "dsl" / "target" / profile / "component_contract"
        if candidate.is_file():
            return [str(candidate)], None
    source = repo / "ocelot" / "runners" / "dsl" / "src" / "component_contract.rs"
    if not source.is_file():
        raise RuntimeError("component_contract CLI not found; pass --validator")
    temp = tempfile.TemporaryDirectory(prefix="component-contract-")
    harness = Path(temp.name) / "harness.rs"
    binary = Path(temp.name) / "component_contract"
    harness.write_text(
        "#[path = \"" + str(source) + "\"]\n"
        "mod component_contract;\n"
        "use std::io::Read;\n"
        "fn main() {\n"
        "    let mut bytes = Vec::new();\n"
        "    if std::io::stdin().read_to_end(&mut bytes).is_err() {\n"
        "        std::process::exit(1);\n"
        "    }\n"
        "    if let Err(error) = component_contract::validate(&bytes) {\n"
        "        eprintln!(\"{error}\");\n"
        "        std::process::exit(1);\n"
        "    }\n"
        "}\n",
        encoding="utf-8",
    )
    subprocess.run(
        ["rustc", "--edition=2021", "-O", str(harness), "-o", str(binary)],
        check=True,
        capture_output=True,
        text=True,
    )
    return [str(binary)], temp


def resolve_rust_worker(path):
    if path is not None:
        return [str(path)], None
    if RUST_WORKER_BINARY.is_file():
        return [str(RUST_WORKER_BINARY)], None
    temp = tempfile.TemporaryDirectory(prefix="node-pilot-rust-")
    binary = Path(temp.name) / "rust_worker"
    subprocess.run(
        ["rustc", "-O", "--edition=2021", str(RUST_WORKER_SOURCE), "-o", str(binary)],
        check=True,
        capture_output=True,
        text=True,
    )
    return [str(binary)], temp


def check_validator(validator_cmd, payload, expected_code, label):
    proc = run_process(validator_cmd, payload, timeout=15)
    if proc.returncode != expected_code:
        raise AssertionError(
            f"{label}: validator exit {proc.returncode}, expected {expected_code}; "
            f"stderr={proc.stderr.decode('utf-8', 'replace')!r}"
        )


def check_workers(node_cmd, rust_cmd, payload, label):
    node_proc = run_process(node_cmd, payload)
    rust_proc = run_process(rust_cmd, payload)
    if node_proc.returncode != 0 or rust_proc.returncode != 0:
        raise AssertionError(
            f"{label}: nonzero worker exit node={node_proc.returncode} "
            f"rust={rust_proc.returncode}"
        )
    if node_proc.stderr or rust_proc.stderr:
        raise AssertionError(
            f"{label}: worker wrote stderr node={node_proc.stderr!r} "
            f"rust={rust_proc.stderr!r}"
        )
    if node_proc.stdout != rust_proc.stdout:
        raise AssertionError(f"{label}: Node/Rust stdout mismatch")
    replies = node_proc.stdout.decode("utf-8").splitlines()
    input_lines = payload.count(b"\n")
    if len(replies) != input_lines + 1:
        raise AssertionError(
            f"{label}: expected {input_lines + 1} replies, got {len(replies)}"
        )
    startup = json.loads(replies[0])
    if startup != {"ok": True, "type": "ready", "protocol": 1}:
        raise AssertionError(f"{label}: bad startup line {startup!r}")
    for raw in replies[1:]:
        reply = json.loads(raw)
        if reply.get("ok") is not True:
            raise AssertionError(f"{label}: generated workload produced error {reply!r}")
    if json.loads(replies[-1]).get("type") != "shutdown":
        raise AssertionError(f"{label}: final reply is not shutdown")
    return node_proc.stdout


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--validator", "--binary", dest="validator", type=Path, default=None,
                        help="component_contract CLI: stdin raw JSONL, exit 0/1")
    parser.add_argument("--node-worker", type=Path, default=WORKER_JS)
    parser.add_argument("--rust-worker", type=Path, default=None)
    parser.add_argument("--seeds", nargs="+", type=int, default=[104729, 130363, 155921])
    parser.add_argument("--ops", type=int, default=180)
    args = parser.parse_args()

    validator_cmd, validator_temp = resolve_validator(args.validator)
    rust_cmd, rust_temp = resolve_rust_worker(args.rust_worker)
    node_cmd = ["node", str(args.node_worker)]
    _keep_temps = (validator_temp, rust_temp)

    accepted = []
    for label, payload in [("minimal", MINIMAL_EXAMPLE), ("full", FULL_EXAMPLE)]:
        check_validator(validator_cmd, payload, 0, label)
        output = check_workers(node_cmd, rust_cmd, payload, label)
        accepted.append({
            "label": label,
            "input": payload.decode("ascii"),
            "lines": payload.count(b"\n"),
            "stdout_sha256": hashlib.sha256(output).hexdigest(),
        })

    workloads = []
    seen_outputs = set()
    for seed in args.seeds:
        payload, counts = generate_workload(seed, args.ops)
        label = f"seed-{seed}"
        check_validator(validator_cmd, payload, 0, label)
        output = check_workers(node_cmd, rust_cmd, payload, label)
        digest = hashlib.sha256(output).hexdigest()
        if digest in seen_outputs:
            raise AssertionError(f"{label}: workload output was not distinct")
        seen_outputs.add(digest)
        workloads.append({
            "seed": seed,
            "input_lines": payload.count(b"\n"),
            "input_bytes": len(payload),
            "input_sha256": hashlib.sha256(payload).hexdigest(),
            "stdout_sha256": digest,
            "node_rust_equal": True,
            "counts": dict(sorted(counts.items())),
        })

    rejected = []
    for name, payload in negative_cases():
        check_validator(validator_cmd, payload, 1, f"reject-{name}")
        rejected.append(name)

    report = {
        "ok": True,
        "validator": validator_cmd,
        "accepted_examples": accepted,
        "workloads": workloads,
        "rejected_controls": rejected,
    }
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, RuntimeError, AssertionError, subprocess.SubprocessError) as error:
        print(f"contract_probe: {error}", file=sys.stderr)
        raise SystemExit(1)
