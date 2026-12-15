#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Python ↔ Rust compatibility checks for the C1 formats.

    compat.py CONTROLLER_DIR TOOL [--work DIR]

CONTROLLER_DIR is a controller/ tree (its auth, key_at_rest, audit_log and
idp modules are imported read-only; api_origin.py comes from --api-origin, with every OZMA_* variable
removed); TOOL is the ozma-controller-auth binary. Everything is written
under a fresh temporary directory (or --work). Exit 0 when every check
passes; one line per check either way.

* JWT: Python-issued tokens verify in Rust; Rust-issued tokens verify in
  Python (auth.verify_jwt) with identical claims; a key Rust generated loads
  in Python's load_jwt_keypair; both JWKS are equal; tampered tokens fail in
  both.
* Password records: Rust records verify in Python and the reverse; records
  outside the pinned profile fail in both.
* Audit log: Rust's verdict equals Python's verify_chain for Python-written
  unkeyed, keyed and v1 chains and for tampered, truncated, stateless and
  wrong-key variants; a chain both implementations appended to verifies in
  both.
* API origins: parse_https_origin agrees on a corpus of inputs.
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ap = argparse.ArgumentParser()
ap.add_argument("controller", type=Path)
ap.add_argument("tool")
ap.add_argument("--work", type=Path)
# api_origin.py is new in the live controller tree and not yet in this branch.
ap.add_argument("--api-origin", type=Path, default=Path("/applications/data/projects/ozma/controller/api_origin.py"))
args = ap.parse_args()

for name in [k for k in os.environ if k.startswith("OZMA_")]:
    del os.environ[name]
sys.path.insert(0, str(args.controller.resolve()))
sys.dont_write_bytecode = True
os.umask(0o077)

import importlib.util  # noqa: E402

_spec = importlib.util.spec_from_file_location("api_origin", args.api_origin)
api_origin = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(api_origin)
import audit_log  # noqa: E402
import auth  # noqa: E402
from idp import IdentityProvider, IdPConfig  # noqa: E402

work = args.work or Path(tempfile.mkdtemp(prefix="ozma-c1-compat-"))
work.mkdir(parents=True, exist_ok=True)
failures = []


def check(name, ok, detail=""):
    print(f"{'ok  ' if ok else 'FAIL'} {name}{(': ' + detail) if detail and not ok else ''}")
    if not ok:
        failures.append(name)


def tool(*a, check_rc=None):
    p = subprocess.run([args.tool, *map(str, a)], capture_output=True, text=True)
    if check_rc is not None and p.returncode != check_rc:
        raise SystemExit(f"{a}: rc {p.returncode}: {p.stderr}")
    return p


# ── JWT ──────────────────────────────────────────────────────────────────────
py_state = work / "py-state"
py_state.mkdir(mode=0o700)
kp = auth.load_jwt_keypair(py_state / "controller-jwt.key", master_key_path=py_state / "controller-master.key")
for label, scopes, sub in [("legacy admin", auth.ALL_SCOPES, "admin"), ("user", ["read", "write"], "u-1")]:
    tok = auth.create_jwt(kp, scopes, 3600, subject=sub)
    p = tool("jwt-verify", "--state-dir", py_state, tok)
    claims = json.loads(p.stdout) if p.returncode == 0 else None
    check(f"Python-issued JWT ({label}) verifies in Rust", claims == auth.verify_jwt(tok, kp.public_key))
rust_tok = tool("jwt-issue", "--state-dir", py_state, "--sub", "u-2", "--scopes", "read,write,admin", check_rc=0).stdout.strip()
py_claims = auth.verify_jwt(rust_tok, kp.public_key)
check("Rust-issued JWT verifies in Python", py_claims is not None and py_claims["sub"] == "u-2"
      and py_claims["scopes"] == ["read", "write", "admin"])
rust_claims = json.loads(tool("jwt-verify", "--state-dir", py_state, rust_tok, check_rc=0).stdout)
check("Rust-issued JWT claims are equal in both", rust_claims == py_claims)
check("Rust-issued JWT has Python's segment layout",
      rust_tok.split(".")[0] == auth._b64url_encode(b'{"alg":"EdDSA","typ":"JWT"}')
      and list(json.loads(auth._b64url_decode(rust_tok.split(".")[1]))) == ["sub", "scopes", "iat", "exp"])
h, p_, s = rust_tok.split(".")
forged = ".".join([h, auth._b64url_encode(json.dumps({"sub": "x", "scopes": ["admin"], "iat": 0, "exp": 9999999999}).encode()), s])
check("tampered JWT fails in Python", auth.verify_jwt(forged, kp.public_key) is None)
check("tampered JWT fails in Rust", tool("jwt-verify", "--state-dir", py_state, forged).returncode == 1)
idp = IdentityProvider(IdPConfig(enabled=True), user_manager=None, signing_key=kp)
check("JWKS (kid, x) equal", json.loads(tool("jwks", "--state-dir", py_state, check_rc=0).stdout) == idp.jwks())
rust_state = work / "rust-state"
tok2 = tool("jwt-issue", "--state-dir", rust_state, "--sub", "admin", "--scopes", "read", check_rc=0).stdout.strip()
kp2 = auth.load_jwt_keypair(rust_state / "controller-jwt.key", master_key_path=rust_state / "controller-master.key")
check("key Rust generated loads in Python (AES-256-GCM envelope)", auth.verify_jwt(tok2, kp2.public_key) is not None)

# ── Passwords ────────────────────────────────────────────────────────────────
rust_record = tool("hash-password", "pw-öäü-1", check_rc=0).stdout.strip()
check("Rust record verifies in Python", auth.verify_password("pw-öäü-1", rust_record))
check("Rust record refuses a wrong password in Python", not auth.verify_password("pw-2", rust_record))
py_record = auth.hash_password("pw-öäü-1")
check("Python record verifies in Rust", tool("verify-password", "pw-öäü-1", py_record).returncode == 0)
check("Python record refuses a wrong password in Rust", tool("verify-password", "pw-2", py_record).returncode == 1)
from nacl.pwhash import argon2id  # noqa: E402
weak = argon2id.str(b"pw", opslimit=2, memlimit=65536 * 1024).decode()
check("out-of-profile record (t=2) refused in Python", not auth.verify_password("pw", weak))
check("out-of-profile record (t=2) refused in Rust", tool("verify-password", "pw", weak).returncode == 1)

# ── Audit log ────────────────────────────────────────────────────────────────
EVENTS = [
    ("scenario", "controller", {"from": "a", "to": "b"}, "info"),
    ("power", "node-1", {"action": "reset", "ratio": 1e-05, "big": 1e16}, "warning"),
    ("serial", "console-1", {"text": "héllo \"q\" \\ \u0001 😀", "n": {"b": [1, 2.0], "a": None}}, "error"),
]
key_file = work / "audit-hmac.key"
key_file.write_bytes(os.urandom(48))
os.chmod(key_file, 0o600)


def py_verify(path, key):
    logger = audit_log.AuditLogger(enabled=True, audit_dir=path.parent)
    return logger.verify_chain(path, key=key)


def rust_verify(path, key):
    a = ["audit-verify", path]
    if key:
        kf = work / "audit-verify.key"
        kf.write_bytes(key)
        os.chmod(kf, 0o600)
        a += ["--key-file", kf]
    return json.loads(tool(*a).stdout)


def compare(name, path, key):
    py, rs = py_verify(path, key), rust_verify(path, key)
    check(f"audit verdict equal: {name}", py == rs, json.dumps({"python": py, "rust": rs}, default=str)[:600])
    return py


def py_chain(name, key):
    d = work / "audit" / name
    if key:
        os.environ[audit_log.HMAC_KEY_ENV] = str(key_file)
    logger = audit_log.AuditLogger(enabled=True, audit_dir=d)
    for e in EVENTS:
        logger.log_event(e[0], e[1], e[2], severity=e[3])
    logger._close_locked()
    os.environ.pop(audit_log.HMAC_KEY_ENV, None)
    return next(d.glob("audit-*.jsonl"))


hmac_key = key_file.read_bytes()
for name, key in [("unkeyed", None), ("keyed", hmac_key)]:
    log = py_chain(name, key)
    v = compare(f"Python {name} chain", log, key)
    check(f"Python {name} chain is valid", v["ok"] and v["head_verified"])
    # Rust appends; Python must accept the extended chain and append again.
    a = ["audit-append", log.parent, "--type", "login", "--source", "controller", "--data", '{"user":"olga","t":1.5}']
    tool(*(a + (["--key-file", key_file] if key else [])), check_rc=0)
    v = compare(f"{name} chain after a Rust append", log, key)
    check(f"{name} chain after a Rust append is valid in Python", v["ok"] and v["head_verified"] and v["entries"] == 4)
    if key:
        os.environ[audit_log.HMAC_KEY_ENV] = str(key_file)
    logger = audit_log.AuditLogger(enabled=True, audit_dir=log.parent)
    logger.log_event("logout", "controller", {"user": "olga"})
    logger._close_locked()
    os.environ.pop(audit_log.HMAC_KEY_ENV, None)
    v = rust_verify(log, key)
    check(f"{name} chain after Rust then Python appends is valid in Rust", v["ok"] and v["entries"] == 5)
    # Variants: field tampering (same length), truncation, missing head state, wrong key.
    base = log.read_text()
    for variant, mutate in [
        ("tampered field", lambda t: t.replace('"reset"', '"rebut"', 1)),
        ("tampered length", lambda t: t.replace('"reset"', '"off"', 1)),
        ("truncated", lambda t: "".join(t.splitlines(True)[:2])),
        ("re-chained tail removed", lambda t: "".join(t.splitlines(True)[:-1])),
    ]:
        log.write_text(mutate(base))
        compare(f"{name} chain, {variant}", log, key)
    log.write_text(base)
    head = audit_log._state_path(log)
    saved = head.read_bytes()
    head.unlink()
    compare(f"{name} chain without head state", log, key)
    head.write_bytes(saved)
    os.chmod(head, 0o600)
    compare(f"{name} chain, wrong key", log, os.urandom(32) if key else hmac_key)
legacy = work / "audit" / "legacy"
legacy.mkdir(parents=True)
lines, prev = [], audit_log.GENESIS
for i, (t, s_, d, _) in enumerate(EVENTS):
    if i == 2:
        prev = audit_log.GENESIS
    ts = 1765762457.25 + i
    hsh = audit_log._legacy_hash(ts, t, s_, d, prev)
    lines.append(json.dumps({"ts": ts, "type": t, "source": s_, "data": d, "hash": hsh}))
    prev = hsh
(legacy / "audit-20251215.jsonl").write_text("\n".join(lines) + "\n")
compare("v1 chain with a restart boundary", legacy / "audit-20251215.jsonl", None)

# ── API origins ──────────────────────────────────────────────────────────────
corpus = ["https://ctrl.example", " https://ctrl.example/ ", "HTTPS://C.Example:8443", "https://[fd00::1]:7443",
          "https://ctrl.example?", "http://ctrl.example", "https://", "https://u:p@ctrl.example",
          "https://ctrl.example/api", "https://ctrl.example?x=1", "https://ctrl.example#f", "ctrl.example",
          "https://ctrl.example:99999", "https://ctrl.example:x", "https://[fd00::1", "https://ctrl.example:0",
          "https://ctrl.example//", "ftp://ctrl.example"]
for value in corpus:
    try:
        py = api_origin.parse_https_origin(value)
    except ValueError:
        py = None
    p = tool("origin", value)
    rs = p.stdout.strip() if p.returncode == 0 else None
    check(f"origin {value!r}", py == rs, f"python {py!r}, rust {rs!r}")

print(f"\n{len(failures)} failure(s); work dir {work}")
if args.work is None:
    shutil.rmtree(work, ignore_errors=True)
sys.exit(1 if failures else 0)
