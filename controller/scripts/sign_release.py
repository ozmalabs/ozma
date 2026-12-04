#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
Sign an OTA artifact with the versioned ``ozma-ota-v2`` envelope.

The private key is stored GPG-encrypted (e.g. encrypted to your YubiKey's
OpenPGP subkey). Signing requires the physical YubiKey to be connected —
GPG will request PIN + touch to decrypt the key, then ``ota_envelope`` signs
the canonical metadata payload. New releases use v2 by default. Raw artifact
signatures (``.sig``) exist only for the explicit legacy migration window.

Setup (one-time):
    # Ed25519
    python controller/scripts/generate_ota_key.py --out /tmp/ozma-ota
    gpg --encrypt --recipient YOUR_KEY_ID /tmp/ozma-ota.key

    # ML-DSA-65 (PEM private key)
    python - <<'EOF'
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric.mldsa import MLDSA65PrivateKey
    key = MLDSA65PrivateKey.generate()
    open('/tmp/ozma-ota-mldsa.key','wb').write(key.private_bytes(
        serialization.Encoding.PEM,
        serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption()))
    EOF
    gpg --encrypt --recipient YOUR_KEY_ID /tmp/ozma-ota-mldsa.key

Usage:
    python controller/scripts/sign_release.py \\
        --key /path/to/ozma-ota.key.gpg \\
        --artifact dist/ozma-controller-v1.2.0.whl \\
        --version 1.2.0 --channel stable

    # Verify the v2 envelope (no key needed):
    python controller/scripts/sign_release.py --verify \\
        --pubkey controller/ota_signing.pub \\
        --artifact dist/ozma-controller-v1.2.0.whl --version 1.2.0

    # Explicit legacy migration only:
    python controller/scripts/sign_release.py --legacy-raw ...
"""
import argparse
import base64
import hashlib
import json
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent.parent))

from ota_envelope import (  # noqa: E402
    ALGORITHMS,
    ED25519,
    OtaEnvelopeError,
    build_envelope,
    build_payload,
    verify_envelope,
)

DEFAULT_KEY_ID = "ota-signing"
DEFAULT_CHANNEL = "stable"


def _decrypt_key(encrypted_key_path: Path) -> bytes:
    """Decrypt the GPG-encrypted private key. Requires YubiKey touch + PIN."""
    result = subprocess.run(
        ["gpg", "--quiet", "--decrypt", str(encrypted_key_path)],
        capture_output=True,
    )
    if result.returncode != 0:
        stderr = result.stderr.decode(errors="replace").strip()
        print(f"ERROR: GPG decryption failed:\n{stderr}", file=sys.stderr)
        print("\nIs your YubiKey connected? Is the GPG agent running?", file=sys.stderr)
        print("Try: gpg --card-status", file=sys.stderr)
        sys.exit(1)
    return result.stdout


def _ed25519_private_bytes(material: bytes) -> bytes:
    # Raw libsodium keys are arbitrary binary data. Check their exact length
    # before stripping whitespace, which could otherwise truncate valid keys.
    if len(material) == 64:
        return material

    stripped = material.strip()
    try:
        decoded = base64.b64decode(stripped, validate=True)
    except Exception:  # noqa: BLE001 - raw key files are accepted too
        decoded = stripped
    if len(decoded) != 64:
        raise OtaEnvelopeError("key", "Ed25519 private key must be 64 bytes")
    return decoded


def _sign_artifact(
    artifact: Path,
    material: bytes,
    *,
    algorithm: str,
    key_id: str,
    channel: str,
    release_id: str,
    version: str,
    issued_at: int,
    expires_at: int,
    legacy_raw: bool,
) -> Path:
    from transport import IdentityKeyPair

    data = artifact.read_bytes()
    if legacy_raw:
        if algorithm != ED25519:
            raise OtaEnvelopeError("algorithm", "legacy raw signatures require Ed25519")
        key = IdentityKeyPair.from_private_bytes(_ed25519_private_bytes(material))
        sig_path = artifact.with_suffix(artifact.suffix + ".sig")
        sig_path.write_bytes(key.sign(data))
        return sig_path

    payload = build_payload(
        artifact_sha256=hashlib.sha256(data).hexdigest(),
        version=version,
        channel=channel,
        release_id=release_id,
        algorithm=algorithm,
        key_id=key_id,
        issued_at=issued_at,
        expires_at=expires_at,
    )
    private_key = (
        _ed25519_private_bytes(material)
        if algorithm == ED25519
        else material
    )
    envelope = build_envelope(payload, private_key)
    sig_path = artifact.with_suffix(artifact.suffix + ".sig.json")
    sig_path.write_text(json.dumps(envelope, indent=2, sort_keys=True) + "\n")
    return sig_path


def _load_public_key(path: Path) -> bytes:
    text = path.read_text().strip()
    try:
        key = bytes.fromhex(text)
    except ValueError:
        try:
            key = base64.b64decode(text, validate=True)
        except Exception as exc:  # noqa: BLE001
            raise OtaEnvelopeError("key", f"public key is not hex or base64: {exc}") from None
    return key


def _verify_artifact(
    artifact: Path,
    public_key: bytes,
    *,
    algorithm: str,
    key_id: str,
    channel: str,
    release_id: str,
    version: str,
    legacy_raw: bool,
) -> None:
    data = artifact.read_bytes()
    if legacy_raw:
        from transport import IdentityKeyPair

        sig_path = artifact.with_suffix(artifact.suffix + ".sig")
        if not sig_path.exists():
            raise OtaEnvelopeError("missing", f"signature file not found: {sig_path}")
        if not IdentityKeyPair.verify(data, sig_path.read_bytes(), public_key):
            raise OtaEnvelopeError("signature", "legacy Ed25519 signature is invalid")
        return

    sig_path = artifact.with_suffix(artifact.suffix + ".sig.json")
    if not sig_path.exists():
        raise OtaEnvelopeError("missing", f"signature envelope not found: {sig_path}")
    try:
        envelope = json.loads(sig_path.read_text())
    except ValueError as exc:
        raise OtaEnvelopeError("malformed", f"signature envelope is not JSON: {exc}") from None
    verify_envelope(
        envelope,
        public_key=public_key,
        algorithm=algorithm,
        key_id=key_id,
        now=int(time.time()),
        expected_sha256=hashlib.sha256(data).hexdigest(),
        expected_version=version,
        expected_release_id=release_id,
        expected_channel=channel,
    )


def _metadata_for(artifact: Path, args: argparse.Namespace) -> tuple[str, str]:
    release_id = args.release_id or artifact.name
    version = args.version or artifact.stem
    return release_id, version


def main() -> None:
    ap = argparse.ArgumentParser(description="Sign or verify ozma-ota-v2 artifacts")
    ap.add_argument("--artifact", required=True, nargs="+",
                    help="Artifact file(s) to sign or verify")
    mode = ap.add_mutually_exclusive_group()
    mode.add_argument("--key", metavar="KEY_GPG",
                      help="Path to GPG-encrypted private key (.key.gpg)")
    mode.add_argument("--verify", action="store_true",
                      help="Verify existing .sig.json envelopes instead of signing")
    ap.add_argument("--pubkey", metavar="PUB",
                    help="Public key hex/base64 file for --verify (default: controller/ota_signing.pub)")
    ap.add_argument("--algorithm", choices=sorted(ALGORITHMS), default=ED25519)
    ap.add_argument("--key-id", default=DEFAULT_KEY_ID)
    ap.add_argument("--channel", default=DEFAULT_CHANNEL)
    ap.add_argument("--release-id", default=None,
                    help="Signed release id (default: artifact filename)")
    ap.add_argument("--version", default=None,
                    help="Signed release version (default: artifact stem)")
    ap.add_argument("--issued-at", type=int, default=None)
    ap.add_argument("--expires-at", type=int, default=None)
    ap.add_argument("--legacy-raw", action="store_true",
                    help="Explicit migration: write/verify a raw .sig instead of v2")
    args = ap.parse_args()

    if not args.verify and not args.key:
        ap.error("Either --key (to sign) or --verify (to verify) is required")

    artifacts = [Path(a) for a in args.artifact]
    for a in artifacts:
        if not a.exists():
            print(f"ERROR: artifact not found: {a}", file=sys.stderr)
            sys.exit(1)

    if args.verify:
        pub_path = Path(args.pubkey) if args.pubkey else (
            Path(__file__).parent.parent / "ota_signing.pub"
        )
        if not pub_path.exists():
            print(f"ERROR: public key not found: {pub_path}", file=sys.stderr)
            sys.exit(1)
        public_key = _load_public_key(pub_path)
        ok = True
        for artifact in artifacts:
            release_id, version = _metadata_for(artifact, args)
            try:
                _verify_artifact(
                    artifact,
                    public_key,
                    algorithm=args.algorithm,
                    key_id=args.key_id,
                    channel=args.channel,
                    release_id=release_id,
                    version=version,
                    legacy_raw=args.legacy_raw,
                )
            except OtaEnvelopeError as error:
                print(f"FAIL  {artifact.name}: {error.detail}", file=sys.stderr)
                ok = False
            else:
                print(f"OK  {artifact.name}")
        sys.exit(0 if ok else 1)

    # Signing path
    key_path = Path(args.key)
    if not key_path.exists():
        print(f"ERROR: key file not found: {key_path}", file=sys.stderr)
        sys.exit(1)

    print("OTA signing requires physical approval.")
    print("Connect your YubiKey now if not already inserted.")
    print("You will be prompted for PIN + physical touch.")
    print()
    material = _decrypt_key(key_path)

    issued_at = int(args.issued_at if args.issued_at is not None else time.time())
    expires_at = int(args.expires_at if args.expires_at is not None else issued_at + 90 * 86400)
    if args.legacy_raw:
        print("WARNING: legacy raw signatures are unversioned and carry no "
              "algorithm/key-id/release metadata.", file=sys.stderr)

    failed = False
    for artifact in artifacts:
        release_id, version = _metadata_for(artifact, args)
        try:
            sig_path = _sign_artifact(
                artifact,
                material,
                algorithm=args.algorithm,
                key_id=args.key_id,
                channel=args.channel,
                release_id=release_id,
                version=version,
                issued_at=issued_at,
                expires_at=expires_at,
                legacy_raw=args.legacy_raw,
            )
        except OtaEnvelopeError as error:
            print(f"ERROR: {artifact.name}: {error.detail}", file=sys.stderr)
            failed = True
            continue
        print(f"Signed  {artifact.name}  →  {sig_path.name}")

    # Zero out key bytes from memory as best-effort
    material = bytes(len(material))
    if failed:
        sys.exit(1)


if __name__ == "__main__":
    main()
