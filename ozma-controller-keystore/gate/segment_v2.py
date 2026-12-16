#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""C4.2 interop helper: Python v2 camera segments for the streamed seal tests.

    segment_v2.py CONTROLLER_DIR KEY_DATA_DIR PASSWORD_FILE COMMAND ...

    key-id                                  print the footage key ID
    encrypt IDENTITY PLAIN OUT [NONCE_HEX]  camera_recording._encrypt_segment
    decrypt IDENTITY IN OUT                 camera_recording._decrypt_segment

CONTROLLER_DIR holds camera_recording.py and key_store.py (imported
read-only, no bytecode written). KEY_DATA_DIR is a key_store.py data
directory of a test fixture (never a live key file), unlocked with the
password in PASSWORD_FILE. IDENTITY is a JSON file with policy_id,
segment_id and recorded_at; key_id is the footage key's. NONCE_HEX fixes
the nonce (os.urandom(12) in _encrypt_segment) so a Rust envelope can be
reproduced byte for byte. A decrypt failure exits 3 with the error class.
"""

import asyncio
import json
import os
import sys
from pathlib import Path

for name in [k for k in os.environ if k.startswith("OZMA_")]:
    del os.environ[name]
controller, key_data, password_file, command, *rest = sys.argv[1:]
sys.path.insert(0, str(Path(controller).resolve()))
sys.dont_write_bytecode = True
os.umask(0o077)

import camera_recording  # noqa: E402
import key_store  # noqa: E402

store = key_store.KeyStore(data_dir=Path(key_data))
password = Path(password_file).read_text()
if not asyncio.new_event_loop().run_until_complete(store.unlock_password(password)):
    sys.exit("unlock failed")
key = store.derive_subkey("footage")
key_id = camera_recording._key_id(key)

if command == "key-id":
    print(key_id)
    sys.exit(0)

ident = json.loads(Path(rest[0]).read_text())
identity = camera_recording.SegmentIdentity(
    policy_id=ident["policy_id"], segment_id=ident["segment_id"], recorded_at=int(ident["recorded_at"]), key_id=key_id,
)
if command == "encrypt":
    plain = Path(rest[1]).read_bytes()
    if len(rest) > 3:
        fixed = bytes.fromhex(rest[3])
        real = os.urandom
        os.urandom = lambda n: fixed if n == 12 else real(n)
    Path(rest[2]).write_bytes(camera_recording._encrypt_segment(plain, key, identity))
elif command == "decrypt":
    try:
        plain = camera_recording._decrypt_segment(Path(rest[1]).read_bytes(), key, identity)
    except camera_recording.CameraRecordingCryptoError as exc:
        print(type(exc).__name__, file=sys.stderr)
        sys.exit(3)
    Path(rest[2]).write_bytes(plain)
else:
    sys.exit(f"unknown command {command}")
