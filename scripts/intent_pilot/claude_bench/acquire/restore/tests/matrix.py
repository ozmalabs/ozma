#!/usr/bin/env python3
"""Crash-point and adversarial equivalence matrix for restore-session.

Drives the real CLI binary and an independently written Python reference
model (tests/reference_model.py), comparing every JSON response, every
successful snapshot's exact bytes, recovery reports, audit log shape, and
secret-redaction properties.
"""
import argparse
import base64
import copy
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from contextlib import suppress
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import reference_model as ref

SECRETS = ["S3CR3T-TOKEN-123", "cfgvalue-9f3a", "S3CR3T-LEAK-999"]


class LineProcess:
    def __init__(self, argv, cwd=None):
        self.proc = subprocess.Popen(
            argv, cwd=cwd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, bufsize=0,
        )
        self.buf = b""

    def readline(self, timeout=15.0):
        deadline = time.time() + timeout
        while b"\n" not in self.buf:
            remaining = deadline - time.time()
            if remaining <= 0:
                raise TimeoutError("timed out reading CLI response")
            import select
            ready, _, _ = select.select([self.proc.stdout], [], [], remaining)
            if not ready:
                raise TimeoutError("timed out reading CLI response")
            chunk = os.read(self.proc.stdout.fileno(), 65536)
            if not chunk:
                return None
            self.buf += chunk
        line, self.buf = self.buf.split(b"\n", 1)
        return line.decode("utf-8")

    def send(self, line):
        self.proc.stdin.write((line + "\n").encode("utf-8"))
        self.proc.stdin.flush()

    def finish(self):
        with suppress(BrokenPipeError, OSError):
            self.proc.stdin.close()
        stderr = self.proc.stderr.read().decode("utf-8", errors="replace")
        rc = self.proc.wait(timeout=15)
        return rc, stderr


def default_state():
    return {
        "generation": 0, "permission_epoch": 0, "transcript": [],
        "permissions": {}, "operations": [], "pending_config": {},
        "pending_credentials": {},
    }


def apply_json_edit(data, edit):
    """Deterministic byte mutation shared by the model's virtual file and disk."""
    try:
        env = json.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return data
    kind = edit["kind"]
    rehash = edit.get("rehash", False)

    def op_by_state(state):
        for op in env["state"]["operations"]:
            if op["state"] == state:
                return op
        return None

    state = env.get("state") if isinstance(env, dict) else None
    if kind == "committed_result":
        op = op_by_state("committed")
        if op:
            op["result"]["tampered"] = True
    elif kind == "sent_authorized":
        op = op_by_state("sent")
        if op:
            op["authorized"] = True
    elif kind == "prepared_recon":
        op = op_by_state("prepared")
        if op:
            op["reconciliation_required"] = True
    elif kind == "op_state_weird":
        if state and state["operations"]:
            state["operations"][0]["state"] = "exploded"
    elif kind == "committed_result_null":
        op = op_by_state("committed")
        if op:
            op["result"] = None
    elif kind == "committed_result_sha_wrong":
        op = op_by_state("committed")
        if op:
            op["result_sha256"] = "0" * 64
    elif kind == "op_remove_result_key":
        if state and state["operations"]:
            state["operations"][0].pop("result", None)
    elif kind == "dup_request":
        if state and len(state["operations"]) >= 2:
            state["operations"][1]["request_id"] = state["operations"][0]["request_id"]
    elif kind == "perm_future":
        if state and state["permissions"]:
            first = min(state["permissions"])
            state["permissions"][first]["epoch"] = state["permission_epoch"] + 1
    elif kind == "transcript_dup":
        if state and state["transcript"]:
            state["transcript"].append(copy.deepcopy(state["transcript"][0]))
    elif kind == "state_extra":
        if state is not None:
            state["extra"] = 1
    elif kind == "gen_mismatch":
        if state is not None:
            state["generation"] += 7
    elif kind == "pending_nonstring":
        if state and state["pending_config"]:
            first = min(state["pending_config"])
            state["pending_config"][first] = 5
    elif kind == "sent_attempts_zero":
        op = op_by_state("sent")
        if op:
            op["attempts"] = 0
    elif kind == "aborted_authorized":
        op = op_by_state("aborted")
        if op:
            op["authorized"] = True
    else:
        raise ValueError(kind)
    if rehash and isinstance(env, dict) and "state" in env:
        env["sha256"] = ref.sha_obj(env["state"])
    return ref.canonical(env)


def mutate(kind, arg, data):
    if kind == "write_b64":
        return base64.b64decode(arg)
    if kind == "write_text":
        return arg.encode("utf-8")
    if kind == "truncate_n":
        return data[:max(0, int(arg))]
    if kind == "truncate_div":
        num, den, offset = arg
        return data[:max(0, min(len(data), len(data) * num // den + offset))]
    if kind == "flip":
        index = int(arg)
        if index < 0:
            index += len(data)
        index = max(0, min(len(data) - 1, index))
        if not data:
            return data
        out = bytearray(data)
        out[index] ^= 0x01
        return bytes(out)
    if kind == "append":
        return data + arg.encode("utf-8")
    if kind == "top_set":
        env = json.loads(data.decode("utf-8"))
        env[arg[0]] = arg[1]
        return ref.canonical(env)
    if kind == "top_del":
        env = json.loads(data.decode("utf-8"))
        env.pop(arg, None)
        return ref.canonical(env)
    if kind == "top_add":
        env = json.loads(data.decode("utf-8"))
        env[arg[0]] = arg[1]
        return ref.canonical(env)
    if kind == "edit_state":
        return apply_json_edit(data, {"kind": arg[0], "rehash": arg[1]})
    if kind == "invalid_utf8":
        return data[: len(data) // 2] + b"\xff\xfe" + data[len(data) // 2:]
    raise ValueError(kind)


class Runner:
    def __init__(self, binary, workdir):
        self.binary = binary
        self.workdir = workdir
        self.model = ref.Model()
        self.failures = []
        self.counts = {
            "scenarios": 0, "responses_compared": 0, "snapshots_compared": 0,
            "audit_lines_checked": 0, "secret_scans": 0, "checks": 0,
        }
        self.categories = {}
        self.scenario_name = ""

    def fail(self, message):
        entry = f"{self.scenario_name}: {message}"
        if len(self.failures) < 50:
            self.failures.append(entry)

    def check(self, condition, message):
        self.counts["checks"] += 1
        if not condition:
            self.fail(message)

    def meta(self, step, used_paths):
        kind = step["meta"]
        path = step["path"]
        actual = path
        if kind == "assert_no_temp":
            directory = os.path.dirname(actual) or "."
            leftovers = sorted(n for n in os.listdir(directory) if ".tmp." in n)
            expected = sorted(step.get("allowed", []))
            self.check(leftovers == expected, f"unexpected temporary snapshot files: {leftovers}")
            return
        if kind == "write_extra":
            data = base64.b64decode(step["data"]) if "data" in step else step["text"].encode()
            os.makedirs(os.path.dirname(actual) or ".", exist_ok=True)
            with open(actual, "wb") as fh:
                fh.write(data)
            self.model.fs[path] = data
            return
        if kind == "remove":
            self.model.fs.pop(path, None)
            if os.path.exists(actual):
                os.remove(actual)
            self.check(not os.path.exists(actual), "remove_file meta failed")
            return
        if kind == "mutate":
            data = self.model.fs.get(path, b"")
            new = mutate(step["kind"], step.get("arg"), data)
            self.model.fs[path] = new
            with open(actual, "wb") as fh:
                fh.write(new)
            return
        raise ValueError(f"unknown meta {kind}")

    def scan_secrets(self, text, label):
        if text is None:
            return
        self.counts["secret_scans"] += 1
        for secret in SECRETS:
            if secret in text:
                self.fail(f"secret value leaked in {label}")

    def parse_args(self, args):
        opts = {}
        index = 0
        while index < len(args):
            opts[args[index]] = args[index + 1]
            index += 2
        return opts

    def compare(self, expected, actual, label):
        self.counts["responses_compared"] += 1
        if expected != actual:
            self.fail(f"{label} mismatch\n  expected: {json.dumps(expected, sort_keys=True)}\n  actual:   {json.dumps(actual, sort_keys=True)}")

    def run_phase(self, phase, scenario):
        mode = phase["mode"]
        args = [a.replace("{dir}", self.workdir) for a in phase.get("args", [])]
        if mode == "serve" or mode == "serve_load":
            self.model.state = default_state()
            startup_report = None
            log_file = os.path.join(self.workdir, "audit.log") if phase.get("log") else None
            run_args = list(args)
            if log_file is not None:
                run_args += ["--log", log_file]
            if mode == "serve_load":
                opts = self.parse_args(args)
                path = opts["--snapshot"]
                epoch = int(opts["--epoch"]) if "--epoch" in opts else None
                expected_rc = 0
                try:
                    _env, state = ref.decode_snapshot_bytes(self.model.fs[path])
                    state, startup_report = ref.restore_transform(state, epoch)
                    self.model.state = state
                except ref.Reject as exc:
                    expected_rc = 2
                    startup_report = {"ok": False, "op": "startup", "accepted": False, "error": exc.code}
                proc = LineProcess([self.binary, "serve"] + run_args)
                if expected_rc != 0:
                    rc, stderr = proc.finish()
                    self.check(rc == 2, f"startup reject exit code {rc} != 2")
                    try:
                        actual_startup = json.loads(stderr.strip())
                    except ValueError:
                        actual_startup = stderr
                    self.compare(expected_rc, 2, "startup rc")
                    self.compare(startup_report, actual_startup, "startup report")
                    self.scan_secrets(stderr, "startup stderr")
                    return
            else:
                proc = LineProcess([self.binary, "serve"] + run_args)
            recorded = []
            for step in phase.get("steps", []):
                if "meta" in step:
                    self.meta(step, None)
                    continue
                if "raw" in step:
                    raw = step["raw"]
                    expected = self.model.handle_line(raw)
                    proc.send(raw)
                    line = proc.readline()
                    actual = json.loads(line) if line is not None else None
                    self.compare(expected, actual, f"raw {raw[:60]!r}")
                    recorded.append(actual)
                    self.scan_secrets(line, "response")
                    continue
                req = step["req"]
                expected = self.model.handle(copy.deepcopy(req))
                proc.send(json.dumps(req, separators=(",", ":"), ensure_ascii=False))
                line = proc.readline()
                try:
                    actual = json.loads(line) if line is not None else None
                except ValueError:
                    actual = line
                self.compare(expected, actual, f"req {req.get('op')} {req.get('request_id', '')}")
                recorded.append(actual)
                self.scan_secrets(line, "response")
                if expected.get("op") == "checkpoint" and expected.get("ok"):
                    path = req["path"]
                    self.check(os.path.exists(path), f"snapshot not written at {path}")
                    if os.path.exists(path):
                        with open(path, "rb") as fh:
                            disk = fh.read()
                        self.counts["snapshots_compared"] += 1
                        self.check(disk == self.model.fs[path], "snapshot bytes differ from reference model")
                        self.check(disk == ref.encode_snapshot(self.model.state)[0],
                                   "snapshot bytes differ from canonical encoding of model state")
            rc, stderr = proc.finish()
            self.check(rc == 0, f"serve exit code {rc} != 0")
            self.scan_secrets(stderr, "serve stderr")
            if startup_report is not None:
                try:
                    actual_startup = json.loads(stderr.strip().splitlines()[0])
                except (ValueError, IndexError):
                    actual_startup = stderr
                self.compare(startup_report, actual_startup, "startup report")
            if phase.get("log"):
                self.check(os.path.exists(log_file), "audit log missing")
                if os.path.exists(log_file):
                    with open(log_file, "r", encoding="utf-8") as fh:
                        log_text = fh.read()
                    self.scan_secrets(log_text, "audit log")
                    entries = [json.loads(line) for line in log_text.splitlines() if line.strip()]
                    self.counts["audit_lines_checked"] += len(entries)
                    self.check(len(entries) == len(recorded), "audit line count mismatch")
                    for index, (entry, resp) in enumerate(zip(entries, recorded), 1):
                        expected_entry = {
                            "seq": index, "op": resp.get("op"),
                            "ok": bool(resp.get("ok")), "error": resp.get("error"),
                        }
                        self.check(set(entry.keys()) == {"seq", "op", "ok", "error"},
                                   "audit entry has unexpected keys")
                        self.check(entry == expected_entry, "audit entry mismatch")
        elif mode == "restore_cmd":
            opts = self.parse_args(args)
            expected_report, expected_rc = self.model_restore_cmd(opts)
            proc = subprocess.run([self.binary, "restore"] + args, capture_output=True, text=True, timeout=20, check=False)
            try:
                actual = json.loads(proc.stdout.strip()) if proc.stdout.strip() else None
            except ValueError:
                actual = proc.stdout
            self.compare(expected_rc, proc.returncode, "restore_cmd exit code")
            self.compare(expected_report, actual, "restore_cmd report")
            self.scan_secrets(proc.stdout + proc.stderr, "restore_cmd output")
            if "--out" in opts:
                out = opts["--out"]
                if expected_rc == 0:
                    self.check(out in self.model.fs, "model missing out")
                    actual_bytes = Path(out).read_bytes() if os.path.exists(out) else None
                    self.counts["snapshots_compared"] += 1
                    self.check(actual_bytes == self.model.fs[out], "restore --out bytes mismatch")
                else:
                    sentinel = phase.get("out_sentinel")
                    if sentinel is not None:
                        actual_bytes = Path(out).read_bytes() if os.path.exists(out) else None
                        self.check(actual_bytes == sentinel.encode(), "rejected restore mutated --out")
        elif mode == "checkpoint_cmd":
            opts = self.parse_args(args)
            expected_report, expected_rc = self.model_checkpoint_cmd(opts)
            proc = subprocess.run([self.binary, "checkpoint"] + args, capture_output=True, text=True, timeout=20, check=False)
            try:
                actual = json.loads(proc.stdout.strip()) if proc.stdout.strip() else None
            except ValueError:
                actual = proc.stdout
            self.compare(expected_rc, proc.returncode, "checkpoint_cmd exit code")
            self.compare(expected_report, actual, "checkpoint_cmd report")
            if expected_rc == 0:
                disk = Path(opts["--snapshot"]).read_bytes()
                self.counts["snapshots_compared"] += 1
                self.check(disk == self.model.fs[opts["--snapshot"]], "checkpoint_cmd snapshot mismatch")
        elif mode == "version_cmd":
            proc = subprocess.run([self.binary, "version"], capture_output=True, text=True, timeout=20, check=False)
            actual = json.loads(proc.stdout)
            expected = {
                "name": "restore-session", "version": "0.1.0",
                "schema_version": ref.SNAPSHOT_VERSION,
                "snapshot_format": ref.SNAPSHOT_FORMAT,
            }
            self.check(proc.returncode == 0, "version exit code")
            self.compare(expected, actual, "version")
        else:
            raise ValueError(mode)

    def model_restore_cmd(self, opts):
        if "--snapshot" not in opts:
            return {"ok": False, "op": "restore", "accepted": False, "error": "invalid_arguments"}, 2
        path = opts["--snapshot"]
        try:
            epoch = int(opts["--epoch"]) if "--epoch" in opts else None
            if epoch is not None and epoch < 0:
                raise ValueError
        except ValueError:
            return {"ok": False, "op": "restore", "accepted": False, "error": "invalid_epoch"}, 2
        if path not in self.model.fs:
            return {"ok": False, "op": "restore", "accepted": False, "error": "snapshot_unreadable"}, 2
        try:
            _env, state = ref.decode_snapshot_bytes(self.model.fs[path])
            state, report = ref.restore_transform(state, epoch)
        except ref.Reject as exc:
            return {"ok": False, "op": "restore", "accepted": False, "error": exc.code}, 2
        if "--out" in opts:
            self.model.fs[opts["--out"]] = ref.canonical(state)
            report["out"] = opts["--out"]
        return report, 0

    def model_checkpoint_cmd(self, opts):
        if "--state" not in opts or "--snapshot" not in opts:
            return {"ok": False, "op": "checkpoint", "error": "invalid_arguments"}, 2
        state_path = opts["--state"]
        if state_path not in self.model.fs:
            return {"ok": False, "op": "checkpoint", "error": "state_unreadable"}, 2
        try:
            state = json.loads(self.model.fs[state_path].decode("utf-8"))
            ref._validate_state_value(state)
        except (UnicodeDecodeError, ValueError, TypeError, KeyError):
            return {"ok": False, "op": "checkpoint", "error": "corrupt_state"}, 2
        state["generation"] += 1
        data, sha = ref.encode_snapshot(state)
        snap = opts["--snapshot"]
        self.model.fs[snap] = data
        return {
            "ok": True, "op": "checkpoint", "path": snap,
            "generation": state["generation"], "sha256": sha,
            "version": ref.SNAPSHOT_VERSION, "bytes": len(data),
        }, 0

    def run_scenario(self, scenario):
        self.scenario_name = scenario["name"]
        if scenario.get("workdir"):
            self.workdir = scenario["workdir"]
        self.counts["scenarios"] += 1
        category = scenario["category"]
        entry = self.categories.setdefault(category, {"scenarios": 0, "pass": 0, "fail": 0})
        entry["scenarios"] += 1
        before_fail = len(self.failures)
        for phase in scenario["phases"]:
            self.run_phase(phase, scenario)
        if len(self.failures) == before_fail:
            entry["pass"] += 1
        else:
            entry["fail"] += 1


def req(op, **kwargs):
    out = {"op": op}
    out.update(kwargs)
    return {"req": out}


def base_operations():
    """A rich live-session script used for crash-point prefixes."""
    sha_a = ref.sha_obj({"tool": "write", "path": "/a"})
    sha_c = ref.sha_obj({"tool": "http", "url": "https://example.invalid/c"})
    ops = [
        req("grant_permission", key="fs.write", decision="allow", epoch=0),
        req("grant_permission", key="net.get", decision="deny", epoch=0),
        req("set_pending_config", key="endpoint", value="cfgvalue-9f3a"),
        req("set_pending_credential", name="api_key", value="S3CR3T-TOKEN-123"),
        req("transcript_append", id="t1", role="user", content="deploy with S3CR3T-TOKEN-123 to cfgvalue-9f3a"),
        req("prepare", request_id="opA", idempotency_id="idA", tool="write", request={"tool": "write", "path": "/a"}),
        req("authorize", request_id="opA", explicit=True),
        req("send", request_id="opA"),
        req("complete", request_id="opA", result={"wrote": 1}),
        req("prepare", request_id="opB", idempotency_id="idB", tool="write", request={"tool": "write", "path": "/b"}),
        req("cancel", request_id="opB"),
        req("prepare", request_id="opC", idempotency_id="idC", tool="http", request={"tool": "http", "url": "https://example.invalid/c"}),
        req("authorize", request_id="opC", explicit=True),
        req("advance_epoch", epoch=3),
        req("grant_permission", key="net.get", decision="allow", epoch=3),
        req("send", request_id="opC"),
    ]
    return ops, sha_a, sha_c


def recovery_operations(sha_a, sha_c, extra_epoch=None):
    ops = [
        req("status"),
        req("transcript_list"),
        req("check_permission", key="fs.write"),
        req("check_permission", key="net.get"),
        req("grant_permission", key="fs.write", decision="allow", epoch=0),
        req("send", request_id="opC"),
        req("authorize", request_id="opC", explicit=True),
        req("send", request_id="opC"),
        req("complete", request_id="opC", result={"late": True}),
        req("abort", request_id="opC"),
        req("reconcile", request_id="opC", probe={"status": "committed", "request_sha256": "f" * 64, "result": {"x": 1}}),
        req("reconcile", request_id="opC", probe={"status": "committed", "request_sha256": sha_c, "result": {"reconciled": True}}),
        req("reconcile", request_id="opC", probe={"status": "absent"}),
        req("retry", request_id="opA", request_sha256=sha_a),
        req("retry", request_id="opA", request_sha256="f" * 64),
        req("retry", request_id="opC", request_sha256=sha_c),
        req("prepare", request_id="opA", idempotency_id="idA", tool="write", request={"tool": "write", "path": "/a"}),
        req("prepare", request_id="opA", idempotency_id="idA", tool="write", request={"tool": "write", "path": "/changed"}),
        req("prepare", request_id="opD", idempotency_id="idD", tool="write", request={"tool": "write", "path": "/d"}),
        req("authorize", request_id="opD", explicit=True),
        req("send", request_id="opD"),
        req("complete", request_id="opD", result={"done": "d"}),
        req("status"),
    ]
    if extra_epoch is not None:
        ops.insert(0, req("grant_permission", key="fs.write", decision="allow", epoch=extra_epoch))
    return ops


def build_scenarios(workdir):
    scenarios = []
    base, sha_a, sha_c = base_operations()
    epochs = [0, 1, 4]
    for epoch in epochs:
        for crash in range(len(base) + 1):
            snap = os.path.join(workdir, f"crash-{epoch}-{crash}.snap")
            phase1_steps = list(base[:crash])
            phase1_steps.append(req("checkpoint", path=snap))
            post = list(base[crash:])
            post.append(req("transcript_append", id="drift", role="assistant", content="post-snapshot drift"))
            post.append(req("set_pending_config", key="late", value="cfgvalue-9f3a-late"))
            phase2_steps = [req("restore", path=snap, epoch=epoch)] + recovery_operations(sha_a, sha_c)
            phase2_steps.append(req("checkpoint", path=os.path.join(workdir, f"crash-{epoch}-{crash}-after.snap")))
            phase2_steps.append(req("status"))
            scenarios.append({
                "name": f"crash-point/epoch={epoch}/crash={crash}",
                "category": "crash_point_matrix",
                "phases": [
                    {"mode": "serve", "steps": phase1_steps, "log": crash % 5 == 0},
                    {"mode": "serve", "steps": phase2_steps},
                ],
            })
    # Epoch regression and fresh-process startup load.
    snap_epoch = os.path.join(workdir, "epoch4.snap")
    regress_steps = [
        req("advance_epoch", epoch=4),
        req("grant_permission", key="fs.write", decision="allow", epoch=4),
        req("prepare", request_id="opE", idempotency_id="idE", tool="write", request={"k": 1}),
        req("authorize", request_id="opE", explicit=True),
        req("checkpoint", path=snap_epoch),
    ]
    scenarios.append({
        "name": "epoch/regression-rejected",
        "category": "epoch_safety",
        "phases": [
            {"mode": "serve", "steps": regress_steps},
            {"mode": "serve_load", "args": ["--snapshot", snap_epoch, "--epoch", "3"], "steps": []},
        ],
    })
    scenarios.append({
        "name": "epoch/plus-one-fresh-process-reapproval",
        "category": "epoch_safety",
        "phases": [
            {"mode": "serve", "steps": regress_steps},
            {"mode": "serve_load", "args": ["--snapshot", snap_epoch, "--epoch", "5"], "log": True,
             "steps": [
                 req("status"),
                 req("check_permission", key="fs.write"),
                 req("grant_permission", key="fs.write", decision="allow", epoch=4),
                 req("grant_permission", key="fs.write", decision="allow", epoch=5),
                 req("check_permission", key="fs.write"),
                 req("send", request_id="opE"),
                 req("authorize", request_id="opE", explicit=True),
                 req("send", request_id="opE"),
                 req("status"),
             ]},
        ],
    })
    # Timeout note: serve_load with steps only supported in success branch.
    # Adversarial snapshots based on one rich committed/sent/prepared/aborted state.
    rich_script = [
        req("grant_permission", key="fs.write", decision="allow", epoch=0),
        req("set_pending_config", key="endpoint", value="cfgvalue-9f3a"),
        req("set_pending_credential", name="api_key", value="S3CR3T-TOKEN-123"),
        req("transcript_append", id="t1", role="user", content="hello S3CR3T-TOKEN-123"),
        req("prepare", request_id="a1", idempotency_id="ia1", tool="write", request={"x": 1}),
        req("authorize", request_id="a1", explicit=True),
        req("send", request_id="a1"),
        req("complete", request_id="a1", result={"ok": 1}),
        req("prepare", request_id="s1", idempotency_id="is1", tool="write", request={"x": 2}),
        req("authorize", request_id="s1", explicit=True),
        req("send", request_id="s1"),
        req("prepare", request_id="p1", idempotency_id="ip1", tool="write", request={"x": 3}),
        req("authorize", request_id="p1", explicit=True),
        req("prepare", request_id="b1", idempotency_id="ib1", tool="write", request={"x": 4}),
        req("cancel", request_id="b1"),
        req("checkpoint", path=os.path.join(workdir, "rich.snap")),
    ]
    rich_path = os.path.join(workdir, "rich.snap")
    scenarios.append({
        "name": "adversarial/rich-baseline",
        "category": "adversarial_snapshot",
        "phases": [{"mode": "serve", "steps": rich_script}],
    })
    with tempfile.TemporaryDirectory() as tmp:
        drive = Runner(None, tmp)
        drive.model = ref.Model()
        for step in rich_script:
            drive.model.handle(step["req"])
        rich_bytes = drive.model.fs[rich_path]

    mutations = []
    for n in [0, 1, 2, 17, len(rich_bytes) // 4, len(rich_bytes) // 2, len(rich_bytes) - 3, len(rich_bytes) - 1]:
        mutations.append((f"truncate-{n}", "truncate_n", n))
    for idx in [0, 1, len(rich_bytes) // 3, len(rich_bytes) // 2, len(rich_bytes) - 2, -1]:
        mutations.append((f"flip-{idx}", "flip", idx))
    mutations += [
        ("append-garbage", "append", "garbage"),
        ("append-object", "append", "{}"),
        ("empty", "write_text", ""),
        ("whitespace", "write_text", "   \n\t "),
        ("invalid-json", "write_text", "{not json"),
        ("empty-object", "write_text", "{}"),
        ("array", "write_text", "[]"),
        ("invalid-utf8", "invalid_utf8", None),
        ("version-2", "top_set", ["version", 2]),
        ("version-99", "top_set", ["version", 99]),
        ("version-string", "top_set", ["version", "1"]),
        ("version-zero", "top_set", ["version", 0]),
        ("version-missing", "top_del", "version"),
        ("format-other", "top_set", ["format", "other.snapshot"]),
        ("format-missing", "top_del", "format"),
        ("format-null", "top_set", ["format", None]),
        ("sha-missing", "top_del", "sha256"),
        ("sha-zeroed", "top_set", ["sha256", "0" * 64]),
        ("sha-uppercase", "top_set", ["sha256", ref.sha_obj(json.loads(rich_bytes)["state"]).upper()]),
        ("extra-top-field", "top_add", ["extensions", {"x": 1}]),
        ("generation-missing", "top_del", "generation"),
        ("state-missing", "top_del", "state"),
        ("committed-result-no-rehash", "edit_state", ["committed_result", False]),
        ("committed-result-rehash", "edit_state", ["committed_result", True]),
        ("committed-null-no-rehash", "edit_state", ["committed_result_null", False]),
        ("committed-null-rehash", "edit_state", ["committed_result_null", True]),
        ("committed-sha-wrong-rehash", "edit_state", ["committed_result_sha_wrong", True]),
        ("sent-authorized-rehash", "edit_state", ["sent_authorized", True]),
        ("prepared-recon-rehash", "edit_state", ["prepared_recon", True]),
        ("op-state-weird-rehash", "edit_state", ["op_state_weird", True]),
        ("op-remove-result-key-rehash", "edit_state", ["op_remove_result_key", True]),
        ("dup-request-rehash", "edit_state", ["dup_request", True]),
        ("perm-future-rehash", "edit_state", ["perm_future", True]),
        ("transcript-dup-rehash", "edit_state", ["transcript_dup", True]),
        ("state-extra-rehash", "edit_state", ["state_extra", True]),
        ("gen-mismatch-no-rehash", "edit_state", ["gen_mismatch", False]),
        ("gen-mismatch-rehash", "edit_state", ["gen_mismatch", True]),
        ("pending-nonstring-rehash", "edit_state", ["pending_nonstring", True]),
        ("sent-attempts-zero-rehash", "edit_state", ["sent_attempts_zero", True]),
        ("aborted-authorized-rehash", "edit_state", ["aborted_authorized", True]),
    ]
    for label, kind, arg in mutations:
        bad_path = os.path.join(workdir, f"bad-{label}.snap")
        good_steps = [
            req("grant_permission", key="fs.write", decision="allow", epoch=0),
            req("transcript_append", id="live", role="user", content="live state before rejected restore"),
            req("prepare", request_id="live1", idempotency_id="live-id", tool="write", request={"live": True}),
            req("authorize", request_id="live1", explicit=True),
            req("send", request_id="live1"),
            req("checkpoint", path=os.path.join(workdir, "live-good.snap")),
            # Copy valid snapshot into bad_path then mutate it on disk/model.
            {"meta": "mutate", "path": bad_path, "kind": "write_b64",
             "arg": base64.b64encode(rich_bytes).decode()},
            {"meta": "mutate", "path": bad_path, "kind": kind, "arg": arg},
            req("transcript_append", id="after", role="assistant", content="must survive rejection"),
            req("restore", path=bad_path, epoch=0),
            req("status"),
            req("transcript_list"),
            req("retry", request_id="live1", request_sha256=ref.sha_obj({"live": True})),
            req("checkpoint", path=os.path.join(workdir, f"live-after-{label}.snap")),
            req("status"),
        ]
        scenarios.append({
            "name": f"adversarial/{label}",
            "category": "adversarial_snapshot",
            "phases": [{"mode": "serve", "steps": good_steps, "log": label in ("truncate-1", "version-2", "committed-result-rehash")}],
        })
    # Missing snapshot and directory path.
    scenarios.append({
        "name": "adversarial/missing-snapshot",
        "category": "adversarial_snapshot",
        "phases": [{"mode": "serve", "steps": [
            req("restore", path=os.path.join(workdir, "does-not-exist.snap"), epoch=0),
            {"meta": "remove", "path": os.path.join(workdir, "gone.snap")},
            req("restore", path=os.path.join(workdir, "gone.snap")),
            req("status"),
        ]}],
    })
    # Restore subcommand rejection preserves --out; valid --out feeds checkpoint subcommand.
    valid_out = os.path.join(workdir, "restored-state.json")
    reject_out = os.path.join(workdir, "reject-out.json")
    bad_snap = os.path.join(workdir, "bad-cmd.snap")
    cmd_good_snap = os.path.join(workdir, "cmd-good.snap")
    scenarios.append({
        "name": "subcommands/restore-and-checkpoint",
        "category": "subcommands",
        "phases": [
            {"mode": "version_cmd"},
            {"mode": "serve", "steps": rich_script},
            {"mode": "restore_cmd", "args": ["--snapshot", rich_path, "--epoch", "1", "--out", valid_out]},
            {"mode": "checkpoint_cmd", "args": ["--state", valid_out, "--snapshot", cmd_good_snap]},
            {"mode": "restore_cmd", "args": ["--snapshot", cmd_good_snap, "--epoch", "2"],
             "steps": []},
            {"mode": "serve", "steps": [
                {"meta": "write_extra", "path": reject_out, "text": "SENTINEL-OUT"},
                {"meta": "mutate", "path": bad_snap, "kind": "write_b64",
                 "arg": base64.b64encode(rich_bytes).decode()},
                {"meta": "mutate", "path": bad_snap, "kind": "truncate_div", "arg": [1, 2, 0]},
            ]},
            {"mode": "restore_cmd", "args": ["--snapshot", bad_snap, "--epoch", "0", "--out", reject_out],
             "out_sentinel": "SENTINEL-OUT"},
        ],
    })
    # Atomic snapshot leftovers and no-temp-file assertion.
    scenarios.append({
        "name": "atomic/stale-temp-ignored",
        "category": "atomic_snapshot",
        "phases": [{"mode": "serve", "steps": [
            req("transcript_append", id="a1", role="user", content="atomic check"),
            {"meta": "write_extra", "path": os.path.join(workdir, ".atomic.snap.tmp.dead"),
             "text": "{\"format\":\"ozma.session.snapshot\",\"version\":1"},
            req("checkpoint", path=os.path.join(workdir, "atomic.snap")),
            {"meta": "assert_no_temp", "path": os.path.join(workdir, "atomic.snap"),
             "allowed": [".atomic.snap.tmp.dead"]},
            req("restore", path=os.path.join(workdir, "atomic.snap"), epoch=0),
            req("status"),
        ]}],
    })
    # Secret redaction and logging hygiene.
    secret_steps = [
        req("set_pending_config", key="endpoint", value="cfgvalue-9f3a"),
        req("set_pending_credential", name="api_key", value="S3CR3T-TOKEN-123"),
        req("transcript_append", id="s1", role="user", content="token S3CR3T-TOKEN-123 and cfgvalue-9f3a"),
        req("transcript_append", id="s2", role="assistant", content="already stored later declared S3CR3T-TOKEN-123"),
        req("status"),
        req("transcript_list"),
        {"raw": "{\"op\":\"set_pending_credential\",\"name\":\"x\",\"value\":\"S3CR3T-LEAK-999\","},
        req("set_pending_config", key="endpoint", value="S3CR3T-LEAK-999"),
        req("transcript_list"),
        req("checkpoint", path=os.path.join(workdir, "secret.snap")),
        req("transcript_list"),
        req("clear_pending", kind="credential", key="api_key"),
        req("clear_pending", kind="config", key="endpoint"),
        req("clear_pending", kind="config", key="endpoint"),
        req("status"),
    ]
    scenarios.append({
        "name": "secrets/redaction-and-audit-log",
        "category": "secret_hygiene",
        "phases": [{"mode": "serve", "steps": secret_steps, "log": True}],
    })
    scenarios.append({
        "name": "secrets/audit-log-on-reject",
        "category": "secret_hygiene",
        "phases": [{"mode": "serve", "log": True, "steps": [
            {"raw": "{\"op\":\"set_pending_config\",\"key\":\"endpoint\",\"value\":\"S3CR3T-LEAK-999\",\"extra\":\"S3CR3T-LEAK-999\""},
            req("set_pending_credential", name="api_key", value="S3CR3T-TOKEN-123"),
            req("transcript_append", id="z", role="user", content="S3CR3T-TOKEN-123"),
            req("status"),
        ]}],
    })
    # Sent-before-crash reconciliation: probe absent aborts, then retry is permitted.
    sent_snap = os.path.join(workdir, "sent-absent.snap")
    sent_req = {"tool": "write", "path": "/sent"}
    sha_sent = ref.sha_obj(sent_req)
    scenarios.append({
        "name": "reconcile/sent-absent-aborts-before-retry",
        "category": "reconciliation",
        "phases": [
            {"mode": "serve", "steps": [
                req("prepare", request_id="r1", idempotency_id="i1", tool="write", request=sent_req),
                req("authorize", request_id="r1", explicit=True),
                req("send", request_id="r1"),
                req("prepare", request_id="r2", idempotency_id="i2", tool="write", request={"tool": "write", "path": "/r2"}),
                req("authorize", request_id="r2", explicit=True),
                req("send", request_id="r2"),
                req("complete", request_id="r2", result={"r2": True}),
                req("checkpoint", path=sent_snap),
            ]},
            {"mode": "serve", "steps": [
                req("restore", path=sent_snap, epoch=0),
                req("status"),
                req("complete", request_id="r1", result={"bad": True}),
                req("abort", request_id="r1"),
                req("retry", request_id="r1", request_sha256=sha_sent),
                req("send", request_id="r1"),
                req("reconcile", request_id="r1", probe={"status": "committed", "request_sha256": "a" * 64, "result": {"n": 1}}),
                req("reconcile", request_id="r1", probe={"status": "absent"}),
                req("status"),
                req("retry", request_id="r1", request_sha256=sha_sent),
                req("send", request_id="r1"),
                req("authorize", request_id="r1", explicit=True),
                req("send", request_id="r1"),
                req("complete", request_id="r1", result={"retried": 2}),
                req("retry", request_id="r1", request_sha256=sha_sent),
                req("prepare", request_id="r1", idempotency_id="i1", tool="write", request=sent_req),
                req("retry", request_id="r2", request_sha256=ref.sha_obj({"tool": "write", "path": "/r2"})),
                req("status"),
            ]},
        ],
    })
    # Sent-before-crash reconciliation: probe committed adopts matching hash and deduplicates.
    sent_adopt = os.path.join(workdir, "sent-adopt.snap")
    scenarios.append({
        "name": "reconcile/sent-committed-adopts-matching-hash",
        "category": "reconciliation",
        "phases": [
            {"mode": "serve", "steps": [
                req("prepare", request_id="a1", idempotency_id="ia1", tool="write", request=sent_req),
                req("authorize", request_id="a1", explicit=True),
                req("send", request_id="a1"),
                req("checkpoint", path=sent_adopt),
            ]},
            {"mode": "serve", "steps": [
                req("restore", path=sent_adopt, epoch=0),
                req("reconcile", request_id="a1", probe={"status": "committed", "request_sha256": sha_sent, "result": {"adopted": True}}),
                req("status"),
                req("prepare", request_id="a1", idempotency_id="ia1", tool="write", request=sent_req),
                req("retry", request_id="a1", request_sha256=sha_sent),
                req("send", request_id="a1"),
                req("status"),
            ]},
        ],
    })
    # Prepared-before-crash: only cancel or explicit new authorization; no automatic replay.
    prep_snap = os.path.join(workdir, "prepared.snap")
    scenarios.append({
        "name": "prepared/restore-requires-explicit-new-authorization-or-cancel",
        "category": "prepared_authorization",
        "phases": [
            {"mode": "serve", "steps": [
                req("prepare", request_id="p1", idempotency_id="ip1", tool="write", request={"tool": "write", "path": "/p1"}),
                req("authorize", request_id="p1", explicit=True),
                req("prepare", request_id="p2", idempotency_id="ip2", tool="write", request={"tool": "write", "path": "/p2"}),
                req("authorize", request_id="p2", explicit=True),
                req("checkpoint", path=prep_snap),
            ]},
            {"mode": "serve", "steps": [
                req("restore", path=prep_snap, epoch=0),
                req("status"),
                req("send", request_id="p1"),
                req("authorize", request_id="p1", explicit=False),
                req("authorize", request_id="p1"),
                req("send", request_id="p1"),
                req("authorize", request_id="p1", explicit=True),
                req("send", request_id="p1"),
                req("complete", request_id="p1", result={"ok": "p1"}),
                req("cancel", request_id="p2"),
                req("status"),
                req("retry", request_id="p2", request_sha256=ref.sha_obj({"tool": "write", "path": "/p2"})),
            ]},
        ],
    })
    # Unique request/idempotency ids and duplicate/conflict codes.
    scenarios.append({
        "name": "ids/uniqueness-duplicate-and-conflict",
        "category": "idempotency",
        "phases": [{"mode": "serve", "steps": [
            req("prepare", request_id="q1", idempotency_id="i1", tool="write", request={"n": 1}),
            req("prepare", request_id="q1", idempotency_id="i2", tool="write", request={"n": 1}),
            req("prepare", request_id="q2", idempotency_id="i1", tool="write", request={"n": 2}),
            req("prepare", request_id="q1", idempotency_id="i1", tool="write", request={"n": 2}),
            req("prepare", request_id="q1", idempotency_id="i1", tool="write", request={"n": 1}),
            req("authorize", request_id="q1"),
            req("authorize", request_id="q1", explicit=False),
            req("authorize", request_id="q1", explicit=True),
            req("send", request_id="q1"),
            req("send", request_id="q1"),
            req("complete", request_id="q1", result={"done": 1}),
            req("complete", request_id="q1", result={"done": 2}),
            req("authorize", request_id="q1", explicit=True),
            req("retry", request_id="q1"),
            req("retry", request_id="q1", request_sha256="0" * 64),
            req("retry", request_id="q1", request_sha256=ref.sha_obj({"n": 1})),
            req("status"),
        ]}],
    })
    # Epoch-scoped deny decisions and live epoch advance invalidating grants.
    ep_snap = os.path.join(workdir, "epoch-deny.snap")
    scenarios.append({
        "name": "epoch/deny-preserved-until-external-change",
        "category": "epoch_safety",
        "phases": [
            {"mode": "serve", "steps": [
                req("grant_permission", key="net.get", decision="deny", epoch=0),
                req("grant_permission", key="fs.write", decision="allow", epoch=0),
                req("check_permission", key="net.get"),
                req("check_permission", key="fs.write"),
                req("checkpoint", path=ep_snap),
                req("advance_epoch", epoch=2),
                req("check_permission", key="fs.write"),
                req("check_permission", key="net.get"),
                req("grant_permission", key="fs.write", decision="allow", epoch=0),
                req("grant_permission", key="fs.write", decision="allow", epoch=2),
                req("check_permission", key="fs.write"),
                req("status"),
            ]},
            {"mode": "serve", "steps": [
                req("restore", path=ep_snap, epoch=0),
                req("check_permission", key="net.get"),
                req("check_permission", key="fs.write"),
                req("restore", path=ep_snap, epoch=1),
                req("check_permission", key="net.get"),
                req("check_permission", key="fs.write"),
                req("grant_permission", key="net.get", decision="deny", epoch=0),
                req("grant_permission", key="net.get", decision="deny", epoch=1),
                req("check_permission", key="net.get"),
                req("status"),
            ]},
        ],
    })
    # Atomic replacement of an existing snapshot and generation progression.
    replace_snap = os.path.join(workdir, "replace.snap")
    scenarios.append({
        "name": "atomic/replace-existing-snapshot",
        "category": "atomic_snapshot",
        "phases": [{"mode": "serve", "steps": [
            req("transcript_append", id="one", role="user", content="first"),
            req("checkpoint", path=replace_snap),
            req("transcript_append", id="two", role="assistant", content="second"),
            req("checkpoint", path=replace_snap),
            {"meta": "assert_no_temp", "path": replace_snap},
            req("restore", path=replace_snap, epoch=0),
            req("status"),
            req("transcript_list"),
        ]}],
    })
    return scenarios


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin", default=os.path.join(HERE, "..", "target", "release", "restore-session"))
    parser.add_argument("--report", default=os.path.join(HERE, "..", "report.json"))
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args()
    binary = os.path.abspath(args.bin)
    if not os.path.exists(binary):
        print(f"binary not found: {binary}", file=sys.stderr)
        return 2
    workdir = tempfile.mkdtemp(prefix="restore-matrix-")
    try:
        scenarios = build_scenarios(workdir)
        # Re-create scenarios per scenario with isolated workdir paths? Paths embed
        # workdir, so each scenario gets a fresh subdirectory and rebuild.
        total = Runner(binary, workdir)
        for index, scenario in enumerate(scenarios):
            sub = os.path.join(workdir, f"s{index:04d}")
            os.makedirs(sub, exist_ok=True)
            # Rebuild paths for this scenario by replacing the base workdir string.
            sub_scenario = rebuild_for_workdir(scenario, workdir, sub)
            sub_scenario["workdir"] = sub
            total.scenario_name = sub_scenario["name"]
            total.run_scenario(sub_scenario)
        report = {
            "suite": "F9 semantically safe session checkpoint/restore",
            "all_passed": len(total.failures) == 0,
            "pass_count": sum(c["pass"] for c in total.categories.values()),
            "fail_count": sum(c["fail"] for c in total.categories.values()),
            "counts": total.counts,
            "categories": total.categories,
            "failures": total.failures,
        }
        with open(args.report, "w", encoding="utf-8") as fh:
            json.dump(report, fh, indent=2, sort_keys=True)
            fh.write("\n")
        print(json.dumps(report, indent=2, sort_keys=True))
        return 0 if report["all_passed"] else 1
    finally:
        if not args.keep:
            shutil.rmtree(workdir, ignore_errors=True)


def rebuild_for_workdir(value, old, new):
    if isinstance(value, str):
        return value.replace(old, new)
    if isinstance(value, list):
        return [rebuild_for_workdir(v, old, new) for v in value]
    if isinstance(value, dict):
        return {k: rebuild_for_workdir(v, old, new) for k, v in value.items()}
    return value


if __name__ == "__main__":
    sys.exit(main())
