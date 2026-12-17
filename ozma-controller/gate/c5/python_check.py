#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""C5 gate: the Python controller loads an export unchanged.

    python_check.py CONTROLLER_SRC SOURCE EXPORT [--zk-password P] [--normalised NAME ...]

SOURCE is the controller directory that was imported, EXPORT the result of
`ozma-controller state export` after import (and possibly a second round
trip). Both are copied to a temporary directory first, so the loaders (which
may write lockout state or tighten modes) never change them. The
controller's own loaders run, with every OZMA_* variable removed:

* users.UserManager, node_tokens.NodeTokenStore, state.AppState (cwd =
  the directory, for nodes_meta.json), auth.load_jwt_keypair,
  pairing.MeshCA, key_store.KeyStore (unlocked with --zk-password),
  mesh_ca.MeshCaIssuer;
* each loads the same values from EXPORT as from SOURCE;
* every Python-written file is byte-identical, except those named with
  --normalised (compared after loading only).

One line per check; exit 1 on any failure. Binds nothing; run it in a
network namespace (the gate uses unshare -rn).
"""
import argparse
import asyncio
import hashlib
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

ap = argparse.ArgumentParser()
ap.add_argument("controller", type=Path)
ap.add_argument("source", type=Path)
ap.add_argument("export", type=Path)
ap.add_argument("--zk-password", default="")
ap.add_argument("--normalised", action="append", default=[])
args = ap.parse_args()

for name in [k for k in os.environ if k.startswith("OZMA_")]:
    del os.environ[name]
os.environ["OZMA_NODE_TOKEN_STORE"] = "/nonexistent/ozma-c5/node_tokens.json"
sys.path.insert(0, str(args.controller.resolve()))
sys.dont_write_bytecode = True

import logging  # noqa: E402

logging.disable(logging.CRITICAL)

import auth  # noqa: E402
import key_store  # noqa: E402
import mesh_ca  # noqa: E402
import pairing  # noqa: E402
from node_tokens import NodeTokenStore  # noqa: E402
from users import UserManager  # noqa: E402

failures = []


def check(name, ok, detail=""):
    print(f"{'ok  ' if ok else 'FAIL'} {name}{(': ' + str(detail)[:300]) if detail and not ok else ''}")
    if not ok:
        failures.append(name)


PYTHON_FILES = [
    "users.json", "node_tokens.json", "nodes_meta.json", "mesh_registry.json",
    "state/controller-master.key", "state/controller-jwt.key",
    "key_data/key.json", "key_data/blob_auth.key", "key_data/unlock_state.json",
    "mesh_ca/mesh-ca.cert.pem", "mesh_ca/mesh-ca.key.pem", "mesh_ca/mesh-ca.next.cert.pem", "mesh_ca/mesh-ca.next.key.pem",
    "mesh_ca/mesh-ca.previous.cert.pem", "mesh_ca/mesh-ca.previous.key.pem", "mesh_ca/mesh-ca.rotation.json",
]

work = Path(tempfile.mkdtemp(prefix="ozma-c5-pycheck-"))
src = work / "source"
exp = work / "export"
shutil.copytree(args.source, src, symlinks=True)
shutil.copytree(args.export, exp, symlinks=True)

for f in PYTHON_FILES:
    a, b = args.source / f, args.export / f
    if not a.exists() and not b.exists():
        continue
    if f in args.normalised:
        check(f"{f}: present in the export (normalised, compared after loading)", b.exists())
        continue
    check(f"{f}: byte-identical", a.exists() and b.exists() and a.read_bytes() == b.read_bytes(),
          f"source {a.exists()} export {b.exists()}")


def users(d):
    m = UserManager(d / "users.json")
    return [u.to_storage() for u in m.list_users()], (m.zone.to_dict() if m.zone else None)


if (src / "users.json").exists():
    s, e = users(src), users(exp)
    check(f"UserManager loads the same {len(s[0])} users (hashes, roles, emails) and zone", s == e, (len(s[0]), len(e[0])))


def tokens(d):
    t = NodeTokenStore(d / "node_tokens.json")
    return t._nodes, t._revoked


if (src / "node_tokens.json").exists():
    s, e = tokens(src), tokens(exp)
    check(f"NodeTokenStore loads the same {len(s[0])} tokens and {len(s[1])} tombstones", s == e, (len(s[0]), len(e[0])))


def meta(d):
    prev = os.getcwd()
    os.chdir(d)
    try:
        from state import AppState
        st = AppState(node_token_store_path=d / "node_tokens.json")
        return st._nodes_meta, {n: st.node_tokens.get(n) for n in st.node_tokens.node_ids()}
    finally:
        os.chdir(prev)


if (src / "nodes_meta.json").exists() or (src / "node_tokens.json").exists():
    s, e = meta(src), meta(exp)
    check(f"AppState loads the same nodes_meta ({len(s[0])} entries) and node tokens", s == e, (s[0], e[0]))


def jwt(d):
    kp = auth.load_jwt_keypair(d / "state/controller-jwt.key", master_key_path=d / "state/controller-master.key")
    return kp.public_key


if (src / "state/controller-jwt.key").exists():
    check("load_jwt_keypair loads the same JWT key", jwt(src) == jwt(exp))
    # A token the source controller issued verifies on the exported key.
    kp_src = auth.load_jwt_keypair(src / "state/controller-jwt.key", master_key_path=src / "state/controller-master.key")
    token = auth.create_jwt(kp_src, ["read"], subject="c5-check")
    claims = auth.verify_jwt(token, jwt(exp))
    check("a JWT issued with the source key verifies with the exported key", bool(claims) and claims.get("sub") == "c5-check")


def registry(d):
    ca = pairing.MeshCA(d / "mesh_registry.json")
    ca.initialise()
    return ca.ca_public_key, ca.controller_keypair.public_key, sorted(n["node_id"] for n in ca.list_nodes())


if (src / "mesh_registry.json").exists():
    s, e = registry(src), registry(exp)
    check(f"MeshCA loads the same CA and controller identity keys and {len(s[2])} paired node(s)", s == e)


def zk(d):
    s = key_store.KeyStore(data_dir=d / "key_data")
    st = s.get_status() if hasattr(s, "get_status") else {}
    sub = None
    if args.zk_password:
        ok = asyncio.new_event_loop().run_until_complete(s.unlock_password(args.zk_password))
        sub = hashlib.sha256(s.derive_subkey("footage")).hexdigest() if ok else None
    return st.get("method"), st.get("state"), sub


if (src / "key_data/key.json").exists():
    s, e = zk(src), zk(exp)
    check("key_store.KeyStore loads the same blob" + (" and unlocks to the same footage subkey" if args.zk_password else ""),
          s == e and (not args.zk_password or e[2] is not None), (s, e))


def issuer(d):
    i = mesh_ca.MeshCaIssuer(d / "mesh_ca")
    i.initialise()
    return i.fingerprint, i.previous_fingerprint, i.overlap_until


if (src / "mesh_ca").exists() and any((src / "mesh_ca").iterdir()):
    s, e = issuer(src), issuer(exp)
    check("MeshCaIssuer loads the same current CA, previous CA and overlap", s == e, (s, e))

check("the export carries the core sidecar (ignored by Python)", (args.export / "ozma-core-export.json").exists())
shutil.rmtree(work, ignore_errors=True)
print(f"{len(failures)} failure(s)")
sys.exit(1 if failures else 0)
