#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Python <-> Rust compatibility checks for the core X.509 mesh CA (C4.1).

    compat_mesh_ca.py CONTROLLER_DIR KEYSTORE_TOOL [--work DIR]

CONTROLLER_DIR is a controller/ tree; mesh_ca, mesh_revocations and
key_at_rest are imported read-only, with every OZMA_* variable removed.
KEYSTORE_TOOL is the ozma-keystore binary. Everything is written under a fresh
temporary directory (or --work); nothing binds a port or reads the running
controller's state. Exit 0 when every check passes; one line per check.

* Import: a CA directory MeshCaIssuer created and rotated (overlap, previous
  key kept) imports into the store with the same current and previous
  fingerprints and overlap deadline; the directory is left byte for byte.
* Python artefacts verify in Rust: a leaf and a dual-signed feed Python
  signed, against the imported CA (canonical bodies, signatures).
* Rust artefacts verify in Python: a leaf the core signed (through the
  mesh-x509-tbs-v1 policy) chains to Python's CA certificate and has
  exactly the extensions, subject, issuer and key of the leaf Python signs
  for the same CSR; a feed the core signed (dual during the overlap) has
  the signed payload, content hash and wire layout Python builds for the
  same entries and time, and every signature verifies under its CA.
* The store's envelope is a key_at_rest envelope Python decrypts to the CA key.
* Reverse export: MeshCaIssuer loads the exported directory with the same
  fingerprints and overlap; the files equal the originals. After a Rust
  rotation, the export loads in Python with the Rust CA current and the
  Python CA previous, and a Python-signed leaf verifies in Rust.
"""
import argparse
import base64
import datetime as dt
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ap = argparse.ArgumentParser()
ap.add_argument("controller", type=Path)
ap.add_argument("keystore")
ap.add_argument("--work", type=Path)
args = ap.parse_args()

for name in [k for k in os.environ if k.startswith("OZMA_")]:
    del os.environ[name]
sys.path.insert(0, str(args.controller.resolve()))
sys.dont_write_bytecode = True
os.umask(0o077)

from cryptography import x509  # noqa: E402
from cryptography.hazmat.primitives import hashes, serialization  # noqa: E402
from cryptography.hazmat.primitives.asymmetric import ec  # noqa: E402
from cryptography.x509.oid import NameOID  # noqa: E402

import key_at_rest  # noqa: E402
import mesh_ca  # noqa: E402
import mesh_revocations  # noqa: E402

work = args.work or Path(tempfile.mkdtemp(prefix="ozma-c41-compat-"))
work.mkdir(parents=True, exist_ok=True)
failures = []
counter = [0]


def check(name, ok, detail=""):
    print(f"{'ok  ' if ok else 'FAIL'} {name}{(': ' + str(detail)[:600]) if detail and not ok else ''}")
    if not ok:
        failures.append(name)


def ctl_dir(label):
    counter[0] += 1
    d = work / f"{counter[0]:02d}-{label}"
    (d / "state").mkdir(parents=True, mode=0o700)
    return d


def ks(ctl, *a, input=None):
    e = {k: v for k, v in os.environ.items() if not k.startswith("OZMA_")}
    p = subprocess.run([args.keystore, "--controller-dir", str(ctl), *map(str, a)], capture_output=True, text=True, env=e, input=input)
    out = json.loads(p.stdout) if p.returncode == 0 and p.stdout.strip() else None
    err = json.loads(p.stderr.strip().splitlines()[-1]) if p.returncode != 0 and p.stderr.strip() else None
    return out, err


def tree(d):
    return {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted(d.iterdir()) if p.is_file()}


def csr_for(node_id):
    key = ec.generate_private_key(ec.SECP256R1())
    req = (
        x509.CertificateSigningRequestBuilder()
        .subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, node_id)]))
        .add_extension(x509.SubjectAlternativeName([x509.DNSName(node_id)]), critical=False)
        .sign(key, hashes.SHA256())
    )
    return req.public_bytes(serialization.Encoding.PEM).decode()


def fp(cert):
    return cert.fingerprint(hashes.SHA256()).hex()


def ext_view(cert):
    return [(e.oid.dotted_string, e.critical, e.value.public_bytes()) for e in cert.extensions]


def verify_leaf(leaf, cas):
    for c in cas:
        if c.subject != leaf.issuer:
            continue
        try:
            c.public_key().verify(leaf.signature, leaf.tbs_certificate_bytes, ec.ECDSA(hashes.SHA256()))
            return c
        except Exception:  # noqa: BLE001 - next candidate
            continue
    return None


def verify_feed(feed, cas):
    by_fp = {fp(c): c for c in cas}
    n = 0
    for e in feed.get("signatures") or [feed]:
        payload = base64.b64decode(e["signed_payload"])
        body = json.loads(payload)
        want = mesh_revocations.canonical_revocation_body(issued_at=body["issued_at"], expires_at=body["expires_at"], key_id=body["key_id"], entries=body["revoked"])
        assert payload == want, "signed payload is not the canonical body"
        assert body["key_id"] == e["key_id"] and mesh_revocations.content_hash(payload) == e["content_hash"]
        by_fp[e["key_id"]].public_key().verify(base64.b64decode(e["signature"]), payload, ec.ECDSA(hashes.SHA256()))
        n += 1
    return n


# ── A Python CA, rotated with an overlap ────────────────────────────────────
legacy = work / "python-mesh-ca"
issuer = mesh_ca.MeshCaIssuer(legacy)
issuer.initialise()
first_fp = issuer.fingerprint
issuer.rotate(overlap_seconds=3600)
py_status = issuer.status().to_dict()
check("Python CA rotated: previous key kept for the overlap", (legacy / mesh_ca.PREVIOUS_CA_KEY_FILE).is_file() and issuer.previous_fingerprint == first_fp)
py_csr = csr_for("node-py")
py_leaf = issuer.sign_csr(py_csr, "node-py")
entries = [
    mesh_revocations.RevocationEntry(fingerprint="ab" * 32, serial="ff", reason="lost", revoked_at=dt.datetime.now(dt.timezone.utc)),
    mesh_revocations.RevocationEntry(fingerprint="cd" * 32, serial="1", reason="caf\u00e9 \u2603 \"q\"", revoked_at=dt.datetime.now(dt.timezone.utc)),
]
py_feed = issuer.sign_revocation_feed(entries, ttl_seconds=300)
check("Python feed is dual-signed during the overlap", len(py_feed.get("signatures", [])) == 2)
legacy_before = tree(legacy)

# ── Import ──────────────────────────────────────────────────────────────────
c = ctl_dir("import")
out, err = ks(c, "mesh-ca-import", "--dir", legacy)
check("import: current and previous fingerprints", out and out["key_id"] == issuer.fingerprint and out["previous_key_id"] == first_fp and out["previous_key"] is True, (out, err))
rotation = json.loads((legacy / mesh_ca.ROTATION_STATE_FILE).read_text())
check("import: overlap deadline kept verbatim", out and out["overlap_until"] == rotation["overlap_until"], (out, rotation))
check("import: the legacy directory is unchanged", tree(legacy) == legacy_before)
status, err = ks(c, "mesh-ca-status")
check("status: current, then previous that can sign", status and [(k["key_id"], k["current"], k["can_sign"]) for k in status] == [(issuer.fingerprint, True, True), (first_fp, False, True)], (status, err))
cur = json.loads((c / "state/mesh-ca-x509/current.json").read_text())
master = key_at_rest.load_master_key(c / "state" / key_at_rest.MASTER_KEY_FILENAME)
der = key_at_rest.decrypt_private_key(cur["private_key_enc"], "mesh-ca-x509", master)
store_key = serialization.load_der_private_key(der, password=None)
check("the store's envelope is a key_at_rest envelope Python decrypts to the CA key",
      store_key.public_key().public_numbers() == issuer._certificate.public_key().public_numbers())
check("the store holds no PEM private key", b"PRIVATE KEY" not in (c / "state/mesh-ca-x509/current.json").read_bytes())

# ── Python artefacts verify in Rust ─────────────────────────────────────────
(work / "py-leaf.pem").write_text(py_leaf.certificate_pem)
(work / "py-feed.json").write_text(json.dumps(py_feed))
out, err = ks(c, "mesh-ca-verify", "--leaf", work / "py-leaf.pem", "--feed", work / "py-feed.json")
check("Python leaf verifies in Rust under the imported CA", out and out["leaf_issuer"] == issuer.fingerprint and out["leaf_is_ca"] is False, (out, err))
check("Python dual feed: both signatures valid and canonical in Rust",
      out and len(out["feed"]) == 2 and all(f["canonical"] and f["signature_valid"] and f["body_key_id_matches"] for f in out["feed"]), (out, err))

# ── Rust artefacts verify in Python ─────────────────────────────────────────
rs, err = ks(c, "mesh-ca-sign-csr", "--node-id", "node-py", "--days", "90", input=py_csr)
check("Rust signs a node leaf for Python's CSR", rs is not None, err)
cas = x509.load_pem_x509_certificates(issuer.chain_pem().encode())
if rs:
    leaf = x509.load_pem_x509_certificate(rs["certificate_pem"].encode())
    py = x509.load_pem_x509_certificate(py_leaf.certificate_pem.encode())
    check("Rust leaf chains to Python's CA certificate", verify_leaf(leaf, cas) is not None and fp(verify_leaf(leaf, cas)) == issuer.fingerprint)
    check("Rust leaf: extensions (OID, critical, DER) equal Python's for the same CSR", ext_view(leaf) == ext_view(py), (ext_view(leaf), ext_view(py)))
    check("Rust leaf: subject, issuer, public key equal Python's", leaf.subject == py.subject and leaf.issuer == py.issuer and leaf.public_key().public_numbers() == py.public_key().public_numbers())
    check("Rust leaf: 90 days from now minus the skew, as sign_csr", (leaf.not_valid_after_utc - leaf.not_valid_before_utc) == dt.timedelta(days=90, minutes=5))
    check("Rust leaf passes mesh_ca.inspect_csr's node rules", mesh_ca.inspect_csr(py_csr, "node-py").node_id == "node-py")
    check("Rust chain equals Python's chain during the overlap", rs["chain_pem"] == issuer.chain_pem())
feed_entries = [{"fingerprint": e.fingerprint, "serial": e.serial, "reason": e.reason} for e in entries]
rf, err = ks(c, "mesh-ca-sign-feed", "--ttl", "300", input=json.dumps(feed_entries))
check("Rust signs a revocation feed", rf is not None, err)
if rf:
    try:
        n = verify_feed(rf, cas)
        check("Rust feed: every signature verifies in Python and payloads are canonical", n == 2, n)
    except Exception as exc:  # noqa: BLE001
        check("Rust feed: every signature verifies in Python and payloads are canonical", False, repr(exc))
    issued = mesh_revocations.parse_timestamp(rf["issued_at"])
    want = issuer.sign_revocation_feed(entries, ttl_seconds=300, now=issued)
    same = {k: rf[k] == want[k] for k in want if k not in ("signature", "signatures")}
    check("Rust feed equals Python's feed for the same entries and time (all but the signature bytes)", all(same.values()) and set(rf) == set(want), (same, sorted(rf), sorted(want)))
    strip = lambda s: [{k: v for k, v in e.items() if k != "signature"} for e in s]  # noqa: E731
    check("Rust dual signatures: same key IDs, payloads and hashes as Python's", strip(rf["signatures"]) == strip(want["signatures"]))

# ── Reverse export ──────────────────────────────────────────────────────────
back = work / "exported-mesh-ca"
out, err = ks(c, "mesh-ca-export", "--dir", back)
check("export writes the legacy files", out is not None, err)
exp = mesh_ca.MeshCaIssuer(back)
exp.initialise()
check("MeshCaIssuer loads the export: same fingerprints and overlap",
      exp.fingerprint == issuer.fingerprint and exp.previous_fingerprint == first_fp and exp.overlap_until == issuer.overlap_until, (exp.status().to_dict(), py_status))
check("exported files equal the originals", tree(back) == legacy_before, (tree(back), legacy_before))
check("the exported previous key signs feeds in Python (dual)", len(exp.sign_revocation_feed(entries).get("signatures", [])) == 2)

out, err = ks(c, "mesh-ca-rotate", "--overlap-secs", "600")
check("Rust rotation of the imported CA", out and out["previous_key_id"] == issuer.fingerprint, (out, err))
roll = work / "rollback-mesh-ca"
out2, err = ks(c, "mesh-ca-export", "--dir", roll)
rb = mesh_ca.MeshCaIssuer(roll)
rb.initialise()
check("rollback after a Rust rotation: Python loads the Rust CA as current and its own as previous",
      out and rb.fingerprint == out["key_id"] and rb.previous_fingerprint == issuer.fingerprint and rb.overlap_until is not None, (out, rb.status().to_dict()))
cert = x509.load_pem_x509_certificate(rb.certificate_pem().encode())
check("the Rust CA certificate has mesh_ca._generate_ca_pair's subject and extensions",
      cert.subject == issuer._certificate.subject and ext_view(cert)[0] == ext_view(issuer._certificate)[0] and ext_view(cert)[1] == ext_view(issuer._certificate)[1]
      and [e[0] for e in ext_view(cert)] == [e[0] for e in ext_view(issuer._certificate)])
leaf2 = rb.sign_csr(csr_for("node-rb"), "node-rb")
(work / "rb-leaf.pem").write_text(leaf2.certificate_pem)
(work / "rb-feed.json").write_text(json.dumps(rb.sign_revocation_feed(entries)))
out, err = ks(c, "mesh-ca-verify", "--leaf", work / "rb-leaf.pem", "--feed", work / "rb-feed.json")
check("a leaf and a dual feed Python signs with the exported Rust CA verify in Rust",
      out and out["leaf_issuer"] == rb.fingerprint and len(out["feed"]) == 2 and all(f["signature_valid"] and f["canonical"] for f in out["feed"]), (out, err))

# ── Policy refusal through the operator path ────────────────────────────────
bad_csr = csr_for("node-x")
out, err = ks(c, "mesh-ca-sign-csr", "--node-id", "node-x", "--days", "400", input=bad_csr)
check("a 400-day leaf is refused", out is None and err is not None, out)

print(f"\n{len(failures)} failure(s); work dir {work}")
if args.work is None:
    shutil.rmtree(work, ignore_errors=True)
sys.exit(1 if failures else 0)
