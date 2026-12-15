#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Python <-> Rust compatibility checks for the C4 key store.

    compat.py CONTROLLER_DIR KEYSTORE_TOOL AUTH_TOOL [--work DIR]

CONTROLLER_DIR is a controller/ tree; its key_store, key_at_rest, pairing,
auth and camera_recording modules are imported read-only, with every OZMA_*
variable removed. KEYSTORE_TOOL is the ozma-keystore binary, AUTH_TOOL the
ozma-controller-auth binary. Everything is written under a fresh temporary
directory (or --work), laid out as a controller directory (state/,
mesh_registry.json, key_data/). Exit 0 when every check passes; one line per
check either way.

* key_store.py: password, export and none blobs written by Python unlock in
  Rust and the reverse, with equal footage subkeys; tampered and downgraded
  blobs are refused by both; lockout state written by either is honoured by
  the other; BIP39 words when the mnemonic package is installed, the hex
  fallback otherwise.
* Identity envelopes: a mesh registry MeshCA created loads in Rust with the
  same keys; one Rust created loads in MeshCA; Rust signs node certificates
  MeshCA verifies.
* Re-wrap: after a Rust re-wrap (new generated master, and to a passphrase
  file) MeshCA and load_jwt_keypair load every key unchanged; the old master
  no longer opens them; after a re-wrap killed mid-rewrite and recovered,
  Python loads every key.
* JWT: a Rust rotation leaves a key load_jwt_keypair loads; tokens issued
  before the rotation still verify in Rust; core-issued tokens (kid, jti)
  verify in auth.verify_jwt.
* The key store root is a key_at_rest envelope Python decrypts.
* A missing master is a typed error in both, and neither generates one.
"""
import argparse
import asyncio
import base64
import hashlib
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
from pathlib import Path

ap = argparse.ArgumentParser()
ap.add_argument("controller", type=Path)
ap.add_argument("keystore")
ap.add_argument("auth")
ap.add_argument("--work", type=Path)
args = ap.parse_args()

for name in [k for k in os.environ if k.startswith("OZMA_")]:
    del os.environ[name]
sys.path.insert(0, str(args.controller.resolve()))
sys.dont_write_bytecode = True
os.umask(0o077)

import auth  # noqa: E402
import key_at_rest  # noqa: E402
import key_store  # noqa: E402
import pairing  # noqa: E402

# Calibration picks up to 256 MiB; the policy floor keeps the checks fast.
async def _fast_calibration(target_ms=1500):
    return 65536
key_store._calibrate_argon2 = _fast_calibration

work = args.work or Path(tempfile.mkdtemp(prefix="ozma-c4-compat-"))
work.mkdir(parents=True, exist_ok=True)
failures = []
counter = [0]


def check(name, ok, detail=""):
    print(f"{'ok  ' if ok else 'FAIL'} {name}{(': ' + str(detail)[:400]) if detail and not ok else ''}")
    if not ok:
        failures.append(name)


def ctl_dir(label):
    counter[0] += 1
    d = work / f"{counter[0]:02d}-{label}"
    (d / "state").mkdir(parents=True, mode=0o700)
    return d


def ks(ctl, *a, env=None, input=None):
    e = {k: v for k, v in os.environ.items() if not k.startswith("OZMA_")}
    e.update(env or {})
    p = subprocess.run([args.keystore, "--controller-dir", str(ctl), *map(str, a)], capture_output=True, text=True, env=e, input=input)
    out = json.loads(p.stdout) if p.returncode == 0 and p.stdout.strip() else None
    err = json.loads(p.stderr.strip().splitlines()[-1]) if p.returncode != 0 and p.stderr.strip() else None
    return out, err


def secret_file(path, text):
    path.write_text(text)
    os.chmod(path, 0o600)
    return path


def key_id(key):
    return hashlib.sha256(key).hexdigest()[:16]


def run(coro):
    return asyncio.new_event_loop().run_until_complete(coro)


# ── key_store.py blobs ──────────────────────────────────────────────────────
c = ctl_dir("zk-python-password")
pw = secret_file(c / "pw", "correct horse battery")
s = key_store.KeyStore(data_dir=c / "key_data")
run(s.init_password("correct horse battery"))
py_footage = key_id(s.derive_subkey("footage"))
out, err = ks(c, "zk-unlock", "--password-file", pw)
check("Python password blob unlocks in Rust with the same footage subkey", out and out["key_id"] == py_footage, (out, err))
out, err = ks(c, "zk-unlock", "--password-file", secret_file(c / "bad", "wrong password!"))
check("wrong password refused in Rust", out and out["unlocked"] is False, (out, err))

c = ctl_dir("zk-rust-password")
pw = secret_file(c / "pw", "zebra staple 42")
out, err = ks(c, "zk-init-password", "--password-file", pw, "--argon2-m", "65536")
s = key_store.KeyStore(data_dir=c / "key_data")
check("Rust password blob is valid in Python", s.get_status()["blob_valid"] and s.get_status()["state"] == "locked", s.get_status())
check("Rust password blob unlocks in Python", run(s.unlock_password("zebra staple 42")))
check("Rust and Python derive the same footage subkey", out and key_id(s.derive_subkey("footage")) == out["footage_key_id"], out)
check("Rust wrote key.json as json.dumps(indent=2, sort_keys=True)",
      (c / "key_data/key.json").read_text() == json.dumps(json.loads((c / "key_data/key.json").read_text()), indent=2, sort_keys=True))
blob = json.loads((c / "key_data/key.json").read_text())
check("Rust blob MAC equals Python's", blob["blob_mac"] == key_store._compute_blob_mac(blob, bytes.fromhex((c / "key_data/blob_auth.key").read_text().strip())))

for label, mutate in [("downgraded argon2_t", lambda b: b.update(argon2_t=2)),
                      ("out-of-policy argon2_m", lambda b: b.update(argon2_m=1024)),
                      ("controller_id changed", lambda b: b.update(controller_id="other")),
                      ("MAC removed", lambda b: b.pop("blob_mac"))]:
    c2 = ctl_dir("zk-tamper")
    shutil.copytree(c / "key_data", c2 / "key_data")
    b = json.loads((c2 / "key_data/key.json").read_text())
    mutate(b)
    (c2 / "key_data/key.json").write_text(json.dumps(b, indent=2, sort_keys=True))
    py = key_store.KeyStore(data_dir=c2 / "key_data").get_status()
    rs, _ = ks(c2, "zk-status")
    check(f"{label}: refused by both", py["blob_error"] and rs and rs["blob_error"] and not py["blob_valid"] and not rs["blob_valid"], (py, rs))

c = ctl_dir("zk-lockout-python")
pw = secret_file(c / "pw", "lockout password")
s = key_store.KeyStore(data_dir=c / "key_data")
run(s.init_password("lockout password"))
s = key_store.KeyStore(data_dir=c / "key_data")
for _ in range(key_store.KeyStore.MAX_ATTEMPTS):
    run(s.unlock_password("nope nope nope"))
out, err = ks(c, "zk-unlock", "--password-file", pw)
check("Python lockout is honoured in Rust", err and err["error"] == "unlock_rate_limited", (out, err))

c = ctl_dir("zk-lockout-rust")
pw = secret_file(c / "pw", "lockout password")
bad = secret_file(c / "bad", "nope nope nope")
ks(c, "zk-init-password", "--password-file", pw, "--argon2-m", "65536")
for _ in range(5):
    ks(c, "zk-unlock", "--password-file", bad)
try:
    run(key_store.KeyStore(data_dir=c / "key_data").unlock_password("lockout password"))
    check("Rust lockout is honoured in Python", False, "unlocked")
except key_store.UnlockRateLimitedError:
    check("Rust lockout is honoured in Python", True)

c = ctl_dir("zk-python-export")
s = key_store.KeyStore(data_dir=c / "key_data")
words = run(s.init_export())
py_footage = key_id(s.derive_subkey("footage"))
out, err = ks(c, "zk-unlock", "--words", " ".join(words))
form = "BIP39 words" if key_store._HAS_BIP39 else "hex fallback"
check(f"Python export blob unlocks in Rust ({form})", out and out["key_id"] == py_footage, (out, err))

c = ctl_dir("zk-rust-export")
out, err = ks(c, "zk-init-export")
s = key_store.KeyStore(data_dir=c / "key_data")
given = out["words"] if key_store._HAS_BIP39 else [out["hex_fallback"]]
check(f"Rust export blob unlocks in Python ({form})", run(s.unlock_export(given)) and key_id(s.derive_subkey("footage")) == out["footage_key_id"], out)
if key_store._HAS_BIP39:
    check("Rust BIP39 words equal Python's encoding of the same key", key_store.bip39_encode(bytes.fromhex(out["hex_fallback"])) == out["words"])

c = ctl_dir("zk-none")
run(key_store.KeyStore(data_dir=c / "key_data").init_none(confirm=True))
rs, _ = ks(c, "zk-status")
check("Python none blob loads in Rust as ephemeral", rs and rs["method"] == "none" and rs["blob_valid"], rs)

# ── Identity envelopes (mesh_registry.json) ─────────────────────────────────
c = ctl_dir("registry-python")
ca = pairing.MeshCA(c / "mesh_registry.json")
ca.initialise()
out, err = ks(c, "public-keys")
keys = {k["purpose"]: base64.b64decode(k["public_key_b64"]) for k in (out or [])}
check("MeshCA registry loads in Rust: controller identity", keys.get("controller-identity") == ca.controller_keypair.public_key, (out, err))
check("MeshCA registry loads in Rust: mesh CA", keys.get("mesh-ca") == ca.ca_public_key)
node_pub = os.urandom(32)
out, err = ks(c, "sign-node-cert", "--node-id", "node-7", "--public-key-hex", node_pub.hex(), "--capabilities", "hid,video", "--not-after", "1893456000.5")
cert = pairing.NodeCertificate(node_id="node-7", public_key=node_pub, capabilities=["hid", "video"], not_after=1893456000.5,
                               signature=bytes.fromhex(out["signature_hex"]) if out else b"")
check("Rust mesh CA signature verifies as a pairing.NodeCertificate", out and cert.verify(ca.ca_public_key), (out, err))
check("Rust node certificate signature equals MeshCA's", out and ca._ca_keypair.sign(cert.to_bytes()) == cert.signature)

c = ctl_dir("registry-rust")
out, err = ks(c, "registry-create")
ca = pairing.MeshCA(c / "mesh_registry.json")
ca.initialise()
check("Rust-written registry loads in MeshCA",
      out and ca.ca_public_key.hex() == out["mesh_ca_public_key"] and ca.controller_keypair.public_key.hex() == out["controller_public_key"], (out, err))

# ── Re-wrap and JWT rotation on a Python-created controller ────────────────
def python_controller(label):
    c = ctl_dir(label)
    ca = pairing.MeshCA(c / "mesh_registry.json")
    ca.initialise()
    kp = auth.load_jwt_keypair(c / "state/controller-jwt.key", master_key_path=c / "state/controller-master.key")
    return c, ca, kp


def python_loads(c, env=None):
    saved = dict(os.environ)
    os.environ.update(env or {})
    try:
        ca = pairing.MeshCA(c / "mesh_registry.json")
        ca.initialise()
        kp = auth.load_jwt_keypair(c / "state/controller-jwt.key", master_key_path=c / "state/controller-master.key")
        return ca.ca_public_key, ca.controller_keypair.public_key, kp.public_key
    finally:
        os.environ.clear()
        os.environ.update(saved)


c, ca, kp = python_controller("rewrap-generate")
before = (ca.ca_public_key, ca.controller_keypair.public_key, kp.public_key)
old_master = (c / "state/controller-master.key").read_bytes()
root, _ = ks(c, "status")
root_env = json.loads((c / "state/controller-keystore.key").read_text())
m = key_at_rest.load_master_key(c / "state/controller-master.key")
check("key store root is a key_at_rest envelope Python decrypts",
      len(key_at_rest.decrypt_private_key(root_env, "controller-keystore-root", m)) == 32)
out, err = ks(c, "rewrap", "--generate")
check("Rust re-wrap (generated master) completes", out and len(out["rewrapped"]) == 4, (out, err))
check("after re-wrap Python loads every key unchanged", python_loads(c) == before)
check("the master changed", (c / "state/controller-master.key").read_bytes() != old_master)
old = c / "old-master.key"
old.write_bytes(old_master)
os.chmod(old, 0o600)
try:
    python_loads(c, {"OZMA_CONTROLLER_MASTER_KEY_FILE": str(old)})
    check("the old master no longer opens the envelopes", False, "loaded")
except key_at_rest.KeyDecryptError:
    check("the old master no longer opens the envelopes", True)

pp = secret_file(c / "passphrase", "an operator passphrase of some length\n")
out, err = ks(c, "rewrap", "--passphrase-file", pp)
check("Rust re-wrap to a passphrase file completes", out is not None, err)
check("Python loads every key with OZMA_CONTROLLER_KEY_PASSPHRASE_FILE",
      python_loads(c, {"OZMA_CONTROLLER_KEY_PASSPHRASE_FILE": str(pp)}) == before)
env = json.loads((c / "state/controller-jwt.key").read_text())
check("passphrase envelopes use scrypt", env["kdf"] == "scrypt" and len(base64.b64decode(env["salt"])) == 16)
out, err = ks(c, "rewrap", "--generate", env={"OZMA_CONTROLLER_KEY_PASSPHRASE_FILE": str(pp)})
check("re-wrap refuses to overwrite an unused default master", err is not None and out is None, out)
(c / "state/controller-master.key").unlink()
out, err = ks(c, "rewrap", "--generate", env={"OZMA_CONTROLLER_KEY_PASSPHRASE_FILE": str(pp)})
check("re-wrap back to a generated master", out is not None and python_loads(c) == before, err)

# Kill mid-rewrite at each step, recover, then Python must load everything.
for step in range(1, 11):
    c, ca, kp = python_controller(f"rewrap-kill-{step}")
    before = (ca.ca_public_key, ca.controller_keypair.public_key, kp.public_key)
    ks(c, "status")  # creates the root: 4 files to re-wrap
    p = subprocess.Popen([args.keystore, "--controller-dir", str(c), "rewrap", "--generate", "--test-pause-after", str(step)],
                         stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    line = p.stderr.readline().strip()
    p.send_signal(signal.SIGKILL)
    p.wait()
    rec, err = ks(c, "rewrap", "--recover")
    try:
        loaded = python_loads(c)
    except Exception as exc:  # noqa: BLE001
        loaded = repr(exc)
    check(f"killed at step {step} ({line}), recovered ({rec and rec['recovery']}): Python loads every key", loaded == before, (loaded, err))

c, ca, kp = python_controller("jwt-rotate")
tok_before = auth.create_jwt(kp, ["read"], 3600, subject="u-1")
core_tok = subprocess.run([args.auth, "jwt-issue", "--state-dir", c / "state", "--sub", "u-2", "--scopes", "read,write", "--core"],
                          capture_output=True, text=True).stdout.strip()
h, p_, _ = core_tok.split(".")
claims = auth.verify_jwt(core_tok, kp.public_key)
check("core-issued token (kid, jti) verifies in auth.verify_jwt", claims is not None and claims["sub"] == "u-2" and "jti" in claims
      and json.loads(auth._b64url_decode(h))["kid"] == hashlib.sha256(kp.public_key).hexdigest()[:16], claims)
out, err = ks(c, "jwt-rotate")
kp2 = auth.load_jwt_keypair(c / "state/controller-jwt.key", master_key_path=c / "state/controller-master.key")
check("Rust-rotated JWT key loads in load_jwt_keypair as the new kid",
      out and hashlib.sha256(kp2.public_key).hexdigest()[:16] == out["current_kid"] and kp2.public_key != kp.public_key, (out, err))
v = subprocess.run([args.auth, "jwt-verify", "--state-dir", c / "state", tok_before], capture_output=True, text=True)
check("a Python token issued before the rotation verifies in Rust during the overlap", v.returncode == 0 and json.loads(v.stdout)["sub"] == "u-1", v.stderr)
jwks, _ = ks(c, "jwks")
check("JWKS publishes both kids", jwks and [k["kid"] for k in jwks["keys"]] == [out["current_kid"], out["retired_kid"]], jwks)
check("Python (no key ring) refuses the pre-rotation token, as documented", auth.verify_jwt(tok_before, kp2.public_key) is None)

# ── Missing master ─────────────────────────────────────────────────────────
c, ca, kp = python_controller("missing-master")
(c / "state/controller-master.key").unlink()
out, err = ks(c, "public-keys")
try:
    auth.load_jwt_keypair(c / "state/controller-jwt.key", master_key_path=c / "state/controller-master.key")
    py_err = None
except key_at_rest.MasterKeyUnavailableError as exc:
    py_err = exc.code
check("missing master: both raise master_key_unavailable", err and err["error"] == "master_key_unavailable" and py_err == "master_key_unavailable", (err, py_err))
check("missing master: neither generated a replacement", not (c / "state/controller-master.key").exists())
(c / "state/controller-master.key").write_bytes(os.urandom(32))
os.chmod(c / "state/controller-master.key", 0o600)
out, err = ks(c, "public-keys")
check("wrong master: Rust raises key_decrypt_failed", err and err["error"] == "key_decrypt_failed", err)

# ── Node tokens (C2) ───────────────────────────────────────────────────────
c, _, _ = python_controller("node-tokens")
sealed, err = ks(c, "node-token-seal", "--node-id", "n1", input="tok-123")
chk, err2 = ks(c, "node-token-check", "--node-id", "n1", input=sealed["sealed"] if sealed else "")
check("node token sealed for n1 opens for n1", sealed and chk and chk["lookup"] == sealed["lookup"] and "tok-123" not in sealed["sealed"], (err, err2))
_, err3 = ks(c, "node-token-check", "--node-id", "n2", input=sealed["sealed"] if sealed else "")
check("node token sealed for n1 does not open for n2", err3 is not None)

print(f"\n{len(failures)} failure(s); work dir {work}")
if args.work is None:
    shutil.rmtree(work, ignore_errors=True)
sys.exit(1 if failures else 0)
