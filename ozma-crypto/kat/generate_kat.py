#!/usr/bin/env python3
"""
Generate known-answer test (KAT) vectors for ozma-crypto from the Python
reference implementation in controller/transport.py.

Usage (from repo root):
    pip install pynacl
    python ozma-crypto/kat/generate_kat.py

The cross-language AEAD vector is written to
tests/fixtures/crypto/aead-packet-v1.json. Commit the regenerated fixture; the
Rust and Python tests both consume it.
"""
import json
import sys
import os

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "../.."))

from controller.transport import (
    hkdf_extract,
    hkdf_expand,
    derive_session_keys,
    encrypt_packet,
    decrypt_packet,
    get_counter,
    PKT_KEYBOARD,
)

# ── Fixed inputs ──────────────────────────────────────────────────────────────

DH_SECRET    = bytes.fromhex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742")
CTRL_EPH_PUB = bytes.fromhex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f")
NODE_EPH_PUB = bytes.fromhex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a")

ZERO_KEY        = bytes(32)
ZERO_NONCE_SEED = bytes(16)

def h(b: bytes) -> str:
    return b.hex()

# ── HKDF-Extract ─────────────────────────────────────────────────────────────

print("=== HKDF-Extract ===")
salt = NODE_EPH_PUB + CTRL_EPH_PUB
prk = hkdf_extract(salt, DH_SECRET)
print(f"PRK = {h(prk)}")

# ── derive_session_keys ───────────────────────────────────────────────────────

print("\n=== derive_session_keys(ctrl-01, node-01) ===")
send_key, recv_key, nonce_seed, session_id = derive_session_keys(
    DH_SECRET, CTRL_EPH_PUB, NODE_EPH_PUB, "ctrl-01", "node-01"
)
print(f"send_key   = {h(send_key)}")
print(f"recv_key   = {h(recv_key)}")
print(f"nonce_seed = {h(nonce_seed)}")
print(f"session_id = {h(session_id)}")

# ── encrypt_packet KAT ────────────────────────────────────────────────────────

print("\n=== encrypt_packet(zero_key, zero_nonce_seed, counter=0, PKT_KEYBOARD, b'ozma') ===")
pkt = encrypt_packet(ZERO_KEY, ZERO_NONCE_SEED, 0, PKT_KEYBOARD, b"ozma")
print(f"full packet = {h(pkt)}")
print(f"header      = {h(pkt[:10])}")
print(f"ciphertext  = {h(pkt[10:])}")
print(f"length      = {len(pkt)}")

result = decrypt_packet(ZERO_KEY, ZERO_NONCE_SEED, pkt)
assert result == (PKT_KEYBOARD, b"ozma"), f"Round-trip failed: {result}"
print("Round-trip: OK")

# ── Cross-language fixture (non-zero key, relative-mouse packet) ─────────────

fixture_key = bytes(range(32))
fixture_seed = bytes(range(0x80, 0x90))
fixture_counter = 0x0102030405060708
fixture_type = 0x05
fixture_plain = b"ozma-aead-kat\x00\x01\x02\xff"
fixture_packet = encrypt_packet(
    fixture_key, fixture_seed, fixture_counter, fixture_type, fixture_plain
)
assert decrypt_packet(fixture_key, fixture_seed, fixture_packet) == (
    fixture_type,
    fixture_plain,
)
fixture = {
    "profile": "ozma-aead-xchacha20poly1305-ietf-v1",
    "source": "controller/transport.py encrypt_packet (PyNaCl/libsodium)",
    "key_hex": fixture_key.hex(),
    "nonce_seed_hex": fixture_seed.hex(),
    "counter": fixture_counter,
    "packet_type": fixture_type,
    "plaintext_hex": fixture_plain.hex(),
    "expected_packet_hex": fixture_packet.hex(),
    "notes": (
        "Wire format version 0x01, type 0x05 (relative mouse), big-endian "
        "counter, 16-byte nonce seed, 16-byte Poly1305 tag. AAD is the 10-byte "
        "header."
    ),
}
fixture_path = os.path.join(
    os.path.dirname(__file__), "../../tests/fixtures/crypto/aead-packet-v1.json"
)
with open(os.path.abspath(fixture_path), "w", encoding="utf-8") as handle:
    json.dump(fixture, handle, indent=2)
    handle.write("\n")
print(f"\nWrote cross-language fixture: {os.path.abspath(fixture_path)}")

# ── get_counter ───────────────────────────────────────────────────────────────

print("\n=== get_counter ===")
pkt42 = encrypt_packet(ZERO_KEY, ZERO_NONCE_SEED, 42, PKT_KEYBOARD, b"x")
print(f"counter from packet with counter=42: {get_counter(pkt42)}")
