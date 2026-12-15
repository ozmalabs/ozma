#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Write the Python-side compatibility fixtures for ozma-controller-auth.

    python3 make_python_fixtures.py CONTROLLER_DIR OUT_DIR

Uses the controller's own modules (auth, key_at_rest, users, audit_log) from
CONTROLLER_DIR, read-only, with every OZMA_* variable removed and every path
under OUT_DIR, so no real controller state is read or written. The fixtures
are committed; re-running replaces them with new random keys, salts and
timestamps, and the Rust tests read whatever is there.

Writes:
  state/controller-master.key, state/controller-jwt.key  JWT key as load_jwt_keypair stores it
  jwt.json              tokens create_jwt issued (expiry 100 years), the public key, kid, JWKS
  password_record.txt   hash_password("replay-admin-password-0")
  users.json            UserManager file with three users (owner, member, guest)
  audit/unkeyed/        v2 SHA-256 chain with head state
  audit/keyed/          v2 HMAC-SHA-256 chain with keyed head state, plus hmac.key
  audit/legacy/         v1 entries (32-hex truncated SHA-256) and a restart boundary
"""
import hashlib
import json
import os
import shutil
import sys
from pathlib import Path

CONTROLLER = Path(sys.argv[1]).resolve()
OUT = Path(sys.argv[2]).resolve()

for name in [k for k in os.environ if k.startswith("OZMA_")]:
    del os.environ[name]
sys.path.insert(0, str(CONTROLLER))
os.umask(0o077)

import auth  # noqa: E402
import audit_log  # noqa: E402
import key_at_rest  # noqa: E402
import users  # noqa: E402
from idp import IdentityProvider, IdPConfig  # noqa: E402

if OUT.exists():
    shutil.rmtree(OUT)
(OUT / "state").mkdir(parents=True, mode=0o700)

# JWT key, exactly as main.py loads it (generated on first use, wrapped under the master key).
keypair = auth.load_jwt_keypair(OUT / "state" / "controller-jwt.key",
                                master_key_path=OUT / "state" / "controller-master.key")
HUNDRED_YEARS = 100 * 365 * 86400
user_id = "3f2b8c1e-4d5a-4b6c-8d7e-9f0a1b2c3d4e"
tokens = {
    "legacy_admin": auth.create_jwt(keypair, auth.ALL_SCOPES, HUNDRED_YEARS),
    "owner_user": auth.create_jwt(keypair, auth.ALL_SCOPES, HUNDRED_YEARS, subject=user_id),
    "guest_user": auth.create_jwt(keypair, [auth.SCOPE_READ], HUNDRED_YEARS, subject=user_id),
    "expired": auth.create_jwt(keypair, auth.ALL_SCOPES, -10),
    "with_aud_iss": auth.create_jwt(keypair, [auth.SCOPE_READ], HUNDRED_YEARS, subject=user_id,
                                    audience="ozma-test", issuer="https://ctrl.example"),
}
idp = IdentityProvider(IdPConfig(enabled=True), user_manager=None, signing_key=keypair)
(OUT / "jwt.json").write_text(json.dumps({
    "public_key_hex": keypair.public_key.hex(),
    "kid": hashlib.sha256(keypair.public_key).hexdigest()[:16],
    "jwks": idp.jwks(),
    "subject_user": user_id,
    "tokens": tokens,
}, indent=2) + "\n")

(OUT / "password_record.txt").write_text(auth.hash_password("replay-admin-password-0") + "\n")

um = users.UserManager(OUT / "users.json")
um.create_user("olga", "Olga Ø", password="owner-pass-1", role="owner", email="olga@example.org")
um.create_user("milo", "Milo", password="member-pass-1", role="member")
um.create_user("gina", "", password="guest-pass-1", role="guest")
um.set_zone(users.Zone(id="zone-1", owner_user_id=um.get_by_username("olga").id, name="Olga's Home"))
(OUT / "users.json.lock").unlink(missing_ok=True)


def write_chain(directory, events):
    logger = audit_log.AuditLogger(enabled=True, audit_dir=directory)
    for event_type, source, data, severity in events:
        logger.log_event(event_type, source, data, severity=severity)
    logger._close_locked()
    return logger


EVENTS = [
    ("scenario", "controller", {"from": "a", "to": "b"}, "info"),
    ("power", "node-1._ozma._udp.local.", {"action": "reset"}, "warning"),
    ("hid_session", "node-1", {"duration_s": 12.5, "keystrokes": 40, "ratio": 1e-05}, "info"),
    ("serial", "console-1", {"text": "héllo \"quoted\" \\ \u0001 😀", "nested": {"b": [1, 2.0], "a": None}}, "error"),
]
write_chain(OUT / "audit" / "unkeyed", EVENTS)

key_path = OUT / "audit" / "hmac.key"
key_path.write_bytes(os.urandom(48))
os.chmod(key_path, 0o600)
os.environ[audit_log.HMAC_KEY_ENV] = str(key_path)
write_chain(OUT / "audit" / "keyed", EVENTS)
del os.environ[audit_log.HMAC_KEY_ENV]

# v1 entries: the pre-v2 writer reset prev_hash to genesis at every start.
legacy = OUT / "audit" / "legacy"
legacy.mkdir(parents=True, mode=0o700)
lines, prev = [], audit_log.GENESIS
for i, (event_type, source, data, _severity) in enumerate(EVENTS):
    if i == 2:
        prev = audit_log.GENESIS  # restart boundary
    ts = 1765762457.25 + i
    h = audit_log._legacy_hash(ts, event_type, source, data, prev)
    lines.append(json.dumps({"ts": ts, "type": event_type, "source": source, "data": data, "hash": h}))
    prev = h
(legacy / "audit-20251215.jsonl").write_text("\n".join(lines) + "\n")
os.chmod(legacy / "audit-20251215.jsonl", 0o600)

for p in sorted(OUT.rglob("*")):
    print(p.relative_to(OUT))
