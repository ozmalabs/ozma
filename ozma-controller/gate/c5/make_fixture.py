#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""C5 fixture: a controller directory written by the Python controller's own
modules, with every core-owned field set.

    make_fixture.py CONTROLLER_SRC OUT [--unsorted-meta]

CONTROLLER_SRC is a controller/ tree (imported read-only, every OZMA_*
variable removed, so nothing resolves to a real controller's state). OUT
must not exist. Run it in a network namespace (the gate uses unshare -rn);
it binds nothing.

Written (Python formats, Python writers):

* users.json: UserManager with an owner (password), a member (email,
  connect account), a guest without password, the migrated admin
  (create_user_with_hash), a login (last_seen), a role change and a zone.
* node_tokens.json: NodeTokenStore with tokens from registration, rotation,
  manual and enrollment sources and two tombstones.
* nodes_meta.json: AppState._save_meta with vm_guest_ip entries (sorted
  insertion order, or unsorted with --unsorted-meta; one non-ASCII node ID).
* state/controller-master.key, state/controller-jwt.key: load_jwt_keypair.
* mesh_registry.json: pairing.MeshCA with an approved and a revoked node.
* key_data/: key_store.KeyStore password blob, its MAC key and lockout state.
* mesh_ca/: mesh_ca.MeshCaIssuer, rotated with a 30-day overlap (previous
  key kept).
* scenarios.json, idp_config.json: not core state (reported, not imported).

Prints a JSON summary (public values only) on stdout.
"""
import argparse
import asyncio
import json
import os
import sys
from pathlib import Path

ap = argparse.ArgumentParser()
ap.add_argument("controller", type=Path)
ap.add_argument("out", type=Path)
ap.add_argument("--unsorted-meta", action="store_true")
args = ap.parse_args()

for name in [k for k in os.environ if k.startswith("OZMA_")]:
    del os.environ[name]
os.environ["OZMA_NODE_TOKEN_STORE"] = "/nonexistent/ozma-c5/node_tokens.json"
sys.path.insert(0, str(args.controller.resolve()))
sys.dont_write_bytecode = True
os.umask(0o022)

import logging  # noqa: E402

logging.disable(logging.CRITICAL)

import auth  # noqa: E402
import key_store  # noqa: E402
import mesh_ca  # noqa: E402
import pairing  # noqa: E402
from node_tokens import NodeTokenStore  # noqa: E402
from users import UserManager, Zone  # noqa: E402


async def _fast_calibration(target_ms=1500):
    return 65536


key_store._calibrate_argon2 = _fast_calibration

out = args.out
out.mkdir(parents=True)
os.chmod(out, 0o700)
(out / "state").mkdir(mode=0o700)

# Keys first (main.py order: the JWT key at boot).
jwt = auth.load_jwt_keypair(out / "state/controller-jwt.key", master_key_path=out / "state/controller-master.key")
reg = pairing.MeshCA(out / "mesh_registry.json")
reg.initialise()
reg.approve_node("desk-a._ozma._udp.local.", os.urandom(32), ["hid", "video"])
reg.approve_node("old-b._ozma._udp.local.", os.urandom(32), ["hid"])
reg.revoke_node("old-b._ozma._udp.local.", reason="decommissioned")

ks = key_store.KeyStore(data_dir=out / "key_data")
asyncio.run(ks.init_password("c5 fixture key store password"))
footage = ks.derive_subkey("footage").hex()
ks2 = key_store.KeyStore(data_dir=out / "key_data")
asyncio.run(ks2.unlock_password("wrong password, recorded in unlock_state"))

issuer = mesh_ca.MeshCaIssuer(out / "mesh_ca")
issuer.initialise()
first = issuer.fingerprint
issuer.rotate(overlap_seconds=30 * 24 * 3600)

users = UserManager(out / "users.json")
admin = users.create_user_with_hash("admin", "Admin", auth.hash_password("c5 admin password"), role="owner")
alice = users.create_user("alice", "Alice \u00c5berg", password="c5 alice password", email="alice@example.test", role="owner")
bob = users.create_user("bob", "Bob", password="c5 bob password", email="bob@example.test", role="member",
                        connect_account_id="connect-acct-bob")
users.create_user("guest", "", role="guest")
users.update_user(bob.id, role="member", email="bob+new@example.test")
users.authenticate("alice", "c5 alice password")
users.set_zone(Zone(id="zone-1", owner_user_id=alice.id, name="Alice's Home", subdomain="alice"))

tokens = NodeTokenStore(out / "node_tokens.json")
tokens.set("desk-a._ozma._udp.local.", "tok-desk-a-registration-0000000000000000000", source="registration")
tokens.set("rack-c._ozma._udp.local.", "tok-rack-c-first-000000000000000000000000000", source="registration")
tokens.set("rack-c._ozma._udp.local.", "tok-rack-c-rotated-00000000000000000000000000", source="rotation")
tokens.set("kiosk-d._ozma._udp.local.", "tok-kiosk-d-manual-000000000000000000000000", source="manual")
tokens.set("phone-e._ozma._udp.local.", "tok-phone-e-enrollment-00000000000000000000", source="enrollment")
tokens.set("gone-f._ozma._udp.local.", "tok-gone-f-00000000000000000000000000000000", source="registration")
tokens.clear("gone-f._ozma._udp.local.")
tokens.clear("never-g._ozma._udp.local.")

os.chdir(out)
from state import AppState  # noqa: E402  (writes nodes_meta.json relative to cwd)

state = AppState(node_token_store_path=out / "node_tokens.json")
meta_ids = ["caf\u00e9-vm._ozma._udp.local.", "desk-a._ozma._udp.local.", "vm-h._ozma._udp.local."]
if args.unsorted_meta:
    meta_ids = list(reversed(meta_ids))
for i, nid in enumerate(meta_ids):
    state._nodes_meta.setdefault(nid, {})["vm_guest_ip"] = f"10.20.0.{10 + i}"
    state._save_meta()

(out / "scenarios.json").write_text(json.dumps({"scenarios": []}, indent=2))
(out / "idp_config.json").write_text(json.dumps({"enabled": False, "issuer_url": "https://c5.example.test", "session_ttl_seconds": 7200}))
os.chmod(out / "idp_config.json", 0o600)

print(json.dumps({
    "jwt_public_key": jwt.public_key.hex(),
    "mesh_ca_public_key": reg.ca_public_key.hex(),
    "controller_public_key": reg.controller_keypair.public_key.hex(),
    "footage_subkey_sha256": __import__("hashlib").sha256(bytes.fromhex(footage)).hexdigest(),
    "mesh_ca_fingerprint": issuer.fingerprint,
    "mesh_ca_previous_fingerprint": first,
    "users": len(users.list_users()),
}))
