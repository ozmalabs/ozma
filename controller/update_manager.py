# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
A/B partition update manager — signed updates with automatic rollback.

Manages the update lifecycle for bare metal controller appliances:
  1. Check for updates (poll update server or detect USB)
  2. Download and verify (SHA256 + Ed25519 signature)
  3. Write to inactive root partition
  4. Swap boot configuration
  5. Reboot
  6. Post-boot health check → confirm or rollback

The update manager runs as part of the controller and also as a
standalone health-check script called from the init system.
"""

from __future__ import annotations

import asyncio
import base64
import binascii
import hashlib
import json
import logging
import os
import shutil
import subprocess
import time
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path
from typing import Any

try:
    from ota_envelope import (
        ALGORITHMS as OTA_ALGORITHMS,
        ED25519 as OTA_ED25519,
        HAVE_ML_DSA,
        ML_DSA_65 as OTA_ML_DSA_65,
        OtaEnvelopeError,
        verify_envelope as verify_ota_envelope,
    )
except ImportError:  # pragma: no cover - package import
    from .ota_envelope import (
        ALGORITHMS as OTA_ALGORITHMS,
        ED25519 as OTA_ED25519,
        HAVE_ML_DSA,
        ML_DSA_65 as OTA_ML_DSA_65,
        OtaEnvelopeError,
        verify_envelope as verify_ota_envelope,
    )

log = logging.getLogger("ozma.update")

BOOT_CONFIG_PATH = Path("/data/config/ozma-boot.json")
SYSLINUX_CFG = Path("/boot/syslinux/syslinux.cfg")
UPDATE_SERVER = "https://updates.ozma.dev/api/v1"
UPDATE_TMP_PATH = Path("/tmp/ozma-update.img")

ED25519_PUBLIC_KEY_LEN = 32
ED25519_SIGNATURE_LEN = 64

# Import Ed25519 verification from transport. The manager is disabled unless
# both the transport verifier and its PyNaCl backend are importable.
try:
    import nacl.bindings  # noqa: F401
    from transport import IdentityKeyPair
    _HAS_CRYPTO = True
except ImportError:
    _HAS_CRYPTO = False


class UpdateError(StrEnum):
    """Typed reasons an update check or apply can fail."""

    DISABLED = "disabled"
    BUSY = "busy"
    INVALID_REQUEST = "invalid_request"
    CHECK_FAILED = "check_failed"
    DOWNLOAD_FAILED = "download_failed"
    HASH_MISMATCH = "hash_mismatch"
    SIGNATURE_MISSING = "signature_missing"
    SIGNATURE_MALFORMED = "signature_malformed"
    SIGNATURE_LENGTH = "signature_length"
    SIGNATURE_INVALID = "signature_invalid"
    SIGNATURE_LEGACY_REJECTED = "signature_legacy_rejected"
    ENVELOPE_MISMATCH = "envelope_mismatch"
    EXPIRED = "expired"
    ROLLBACK = "rollback"
    WRITE_FAILED = "write_failed"
    CRYPTO_UNAVAILABLE = "crypto_unavailable"
    INTERNAL = "internal_error"


class UpdateDisabledReason(StrEnum):
    """Why the update manager is not allowed to apply updates."""

    CRYPTO_UNAVAILABLE = "crypto_unavailable"
    SIGNING_KEY_MISSING = "signing_key_missing"
    SIGNING_KEY_MALFORMED = "signing_key_malformed"


@dataclass(frozen=True)
class UpdateCheckResult:
    available: bool = False
    update: dict[str, Any] | None = None
    error: UpdateError | None = None
    detail: str = ""

    def __bool__(self) -> bool:
        return self.available

    def to_dict(self) -> dict[str, Any]:
        return {
            "available": self.available,
            "update": self.update,
            "error": self.error.value if self.error else None,
            "detail": self.detail,
        }


@dataclass(frozen=True)
class UpdateApplyResult:
    ok: bool = False
    error: UpdateError | None = None
    detail: str = ""

    def __bool__(self) -> bool:
        return self.ok

    def to_dict(self) -> dict[str, Any]:
        return {
            "ok": self.ok,
            "error": self.error.value if self.error else None,
            "detail": self.detail,
        }


@dataclass
class SlotInfo:
    version: str = ""
    image_hash: str = ""
    installed_at: str = ""
    boot_count_since_update: int = 0
    healthy: bool = False
    pending_validation: bool = False

    def to_dict(self) -> dict:
        return {
            "version": self.version,
            "image_hash": self.image_hash,
            "installed_at": self.installed_at,
            "boot_count_since_update": self.boot_count_since_update,
            "healthy": self.healthy,
            "pending_validation": self.pending_validation,
        }

    @classmethod
    def from_dict(cls, d: dict) -> "SlotInfo":
        return cls(**{k: v for k, v in d.items() if k in cls.__dataclass_fields__})


@dataclass
class BootConfig:
    active_slot: str = "a"
    slot_a: SlotInfo | None = None
    slot_b: SlotInfo | None = None
    max_boot_attempts: int = 3
    update_channel: str = "stable"

    def to_dict(self) -> dict:
        return {
            "active_slot": self.active_slot,
            "slot_a": self.slot_a.to_dict() if self.slot_a else {},
            "slot_b": self.slot_b.to_dict() if self.slot_b else {},
            "max_boot_attempts": self.max_boot_attempts,
            "update_channel": self.update_channel,
        }

    @classmethod
    def from_dict(cls, d: dict) -> "BootConfig":
        return cls(
            active_slot=d.get("active_slot", "a"),
            slot_a=SlotInfo.from_dict(d.get("slot_a", {})),
            slot_b=SlotInfo.from_dict(d.get("slot_b", {})),
            max_boot_attempts=d.get("max_boot_attempts", 3),
            update_channel=d.get("update_channel", "stable"),
        )

    @property
    def active(self) -> SlotInfo:
        return self.slot_a if self.active_slot == "a" else self.slot_b

    @property
    def inactive(self) -> SlotInfo:
        return self.slot_b if self.active_slot == "a" else self.slot_a

    @property
    def inactive_slot_name(self) -> str:
        return "b" if self.active_slot == "a" else "a"

    @property
    def inactive_device(self) -> str:
        """Device path for the inactive root partition."""
        # Detect by label
        label = f"ozma-root-{self.inactive_slot_name}"
        result = subprocess.run(
            ["blkid", "-L", label], capture_output=True, text=True,
        )
        if result.returncode == 0:
            return result.stdout.strip()
        # Fallback: assume standard layout
        return f"/dev/sda{'3' if self.inactive_slot_name == 'b' else '2'}"


def load_boot_config() -> BootConfig:
    if BOOT_CONFIG_PATH.exists():
        return BootConfig.from_dict(json.loads(BOOT_CONFIG_PATH.read_text()))
    return BootConfig(slot_a=SlotInfo(healthy=True), slot_b=SlotInfo())


def save_boot_config(config: BootConfig) -> None:
    BOOT_CONFIG_PATH.parent.mkdir(parents=True, exist_ok=True)
    BOOT_CONFIG_PATH.write_text(json.dumps(config.to_dict(), indent=2))


class UpdateManager:
    """Manages A/B updates for the controller appliance.

    The manager is fail-closed: it only reports or applies updates when a
    valid Ed25519 public key was loaded and every artifact carries a verified
    signature. A missing or malformed key disables the manager for its whole
    lifetime; it never falls back to SHA-256-only updates.
    """

    def __init__(
        self,
        firmware_ca_pubkey: bytes | None = None,
        *,
        signing_algorithm: str = OTA_ED25519,
        key_id: str = "ota-signing",
        allow_legacy_raw_ed25519: bool = False,
        clock: Any | None = None,
    ) -> None:
        self._config = load_boot_config()
        self._ca_pubkey: bytes | None = None
        self._signing_algorithm = str(signing_algorithm or "").strip().lower()
        self._key_id = str(key_id or "").strip()
        self._allow_legacy_raw_ed25519 = bool(allow_legacy_raw_ed25519)
        self._clock = clock
        self._disabled_reason: UpdateDisabledReason | None = None
        self._disabled_detail = ""
        self._last_error: UpdateError | None = None
        self._checking = False
        self._applying = False
        self._configure_signing_key(firmware_ca_pubkey)

    @property
    def config(self) -> BootConfig:
        return self._config

    @property
    def enabled(self) -> bool:
        """True only when a valid signing key and crypto backend are loaded."""
        return self._disabled_reason is None and self._ca_pubkey is not None

    @property
    def disabled_reason(self) -> UpdateDisabledReason | None:
        return self._disabled_reason

    def _configure_signing_key(self, firmware_ca_pubkey: bytes | None) -> None:
        if self._signing_algorithm not in OTA_ALGORITHMS:
            self._disable(
                UpdateDisabledReason.SIGNING_KEY_MALFORMED,
                f"unsupported OTA signature algorithm: {self._signing_algorithm!r}",
            )
            return
        if self._signing_algorithm == OTA_ML_DSA_65:
            if not HAVE_ML_DSA:
                self._disable(
                    UpdateDisabledReason.CRYPTO_UNAVAILABLE,
                    "ML-DSA-65 verification backend is unavailable",
                )
                return
        elif not _HAS_CRYPTO:
            self._disable(
                UpdateDisabledReason.CRYPTO_UNAVAILABLE,
                "controller transport/PyNaCl is unavailable; Ed25519 verification "
                "cannot run",
            )
            return
        if not self._key_id:
            self._disable(
                UpdateDisabledReason.SIGNING_KEY_MALFORMED,
                "OTA signing key id was not supplied",
            )
            return
        if firmware_ca_pubkey is None or firmware_ca_pubkey == b"":
            self._disable(
                UpdateDisabledReason.SIGNING_KEY_MISSING,
                "OTA signing public key was not supplied",
            )
            return
        if not isinstance(firmware_ca_pubkey, (bytes, bytearray)):
            self._disable(
                UpdateDisabledReason.SIGNING_KEY_MALFORMED,
                f"OTA signing public key must be bytes, got "
                f"{type(firmware_ca_pubkey).__name__}",
            )
            return
        key = bytes(firmware_ca_pubkey)
        expected = 32 if self._signing_algorithm == OTA_ED25519 else 1952
        if len(key) != expected:
            self._disable(
                UpdateDisabledReason.SIGNING_KEY_MALFORMED,
                f"OTA {self._signing_algorithm} public key must be {expected} bytes, "
                f"got {len(key)}",
            )
            return
        self._ca_pubkey = key
        log.info(
            "OTA update signing key loaded (%s / key %s, fingerprint %s); v2 "
            "envelopes are required",
            self._signing_algorithm,
            self._key_id,
            self._key_fingerprint(),
        )

    def _disable(
        self, reason: UpdateDisabledReason, detail: str
    ) -> None:
        self._disabled_reason = reason
        self._disabled_detail = detail
        log.error(
            "OTA update manager DISABLED (%s): %s. No update will be checked, "
            "downloaded, or applied.",
            reason.value,
            detail,
        )

    def _key_fingerprint(self) -> str | None:
        if self._ca_pubkey is None:
            return None
        return hashlib.sha256(self._ca_pubkey).hexdigest()[:16]

    def _now(self) -> int:
        if callable(self._clock):
            return int(self._clock())
        return int(time.time())

    @staticmethod
    def _version_tuple(version: str) -> tuple[int, ...] | None:
        parts = str(version or "").strip().lstrip("v").split(".")
        try:
            return tuple(int(part.split("-")[0]) for part in parts)
        except (TypeError, ValueError):
            return None

    def _reject_rollback(self, new_version: str) -> UpdateApplyResult | None:
        current = self._config.active.version
        if not current or not new_version:
            return None
        current_parts = self._version_tuple(current)
        new_parts = self._version_tuple(new_version)
        if current_parts is not None and new_parts is not None:
            if new_parts <= current_parts:
                return self._fail_apply(
                    UpdateError.ROLLBACK,
                    f"update version {new_version} is not newer than active {current}",
                )
        return None

    @staticmethod
    def _map_envelope_error(error: OtaEnvelopeError) -> UpdateError:
        if error.code == "missing":
            return UpdateError.SIGNATURE_MISSING
        if error.code == "malformed":
            return UpdateError.SIGNATURE_MALFORMED
        if error.code == "length":
            return UpdateError.SIGNATURE_LENGTH
        if error.code == "expired":
            return UpdateError.EXPIRED
        if error.code == "signature":
            return UpdateError.SIGNATURE_INVALID
        return UpdateError.ENVELOPE_MISMATCH

    def _disabled_detail_text(self) -> str:
        reason = self._disabled_reason.value if self._disabled_reason else "disabled"
        return f"updates disabled ({reason}): {self._disabled_detail}"

    def _fail_apply(self, error: UpdateError, detail: str) -> UpdateApplyResult:
        self._last_error = error
        log.error("Update rejected (%s): %s", error.value, detail)
        return UpdateApplyResult(ok=False, error=error, detail=detail)

    def _fail_check(self, error: UpdateError, detail: str) -> UpdateCheckResult:
        self._last_error = error
        log.error("Update check failed (%s): %s", error.value, detail)
        return UpdateCheckResult(available=False, error=error, detail=detail)

    @staticmethod
    def _decode_signature(
        signature_b64: Any,
    ) -> tuple[bytes | None, UpdateError | None, str]:
        """Strictly decode the mandatory 64-byte Ed25519 signature."""
        if not isinstance(signature_b64, str) or not signature_b64.strip():
            return (
                None,
                UpdateError.SIGNATURE_MISSING,
                "Update is missing a non-empty Ed25519 signature",
            )
        try:
            signature = base64.b64decode(signature_b64.strip(), validate=True)
        except (binascii.Error, ValueError) as exc:
            return (
                None,
                UpdateError.SIGNATURE_MALFORMED,
                f"Update signature is not strict base64: {exc}",
            )
        if len(signature) != ED25519_SIGNATURE_LEN:
            return (
                None,
                UpdateError.SIGNATURE_LENGTH,
                f"Update signature must be {ED25519_SIGNATURE_LEN} bytes, "
                f"got {len(signature)}",
            )
        return signature, None, ""

    # ── Check for updates ───────────────────────────────────────────────────

    async def check_for_update(self) -> UpdateCheckResult:
        """Check the update server for a new version.

        Returns a typed result. When the manager is disabled this returns
        ``UpdateError.DISABLED`` without making a network request.
        """
        if not self.enabled:
            return self._fail_check(
                UpdateError.DISABLED, self._disabled_detail_text()
            )
        if self._checking:
            return self._fail_check(
                UpdateError.BUSY, "an update check is already in progress"
            )

        import urllib.request

        current = self._config.active.version
        channel = self._config.update_channel

        self._checking = True
        try:
            loop = asyncio.get_running_loop()
            def _check():
                url = f"{UPDATE_SERVER}/updates/check"
                data = json.dumps({
                    "current_version": current,
                    "current_slot": self._config.active_slot,
                    "channel": channel,
                    "hw_type": "x86_64",
                }).encode()
                req = urllib.request.Request(
                    url, data=data,
                    headers={"Content-Type": "application/json"},
                )
                with urllib.request.urlopen(req, timeout=10) as r:
                    return json.loads(r.read())
            result = await loop.run_in_executor(None, _check)
            if result and result.get("available"):
                self._last_error = None
                return UpdateCheckResult(available=True, update=result)
            self._last_error = None
            return UpdateCheckResult(available=False)
        except Exception as e:
            return self._fail_check(UpdateError.CHECK_FAILED, str(e))
        finally:
            self._checking = False

    # ── Apply update ────────────────────────────────────────────────────────

    async def apply_update(self, update_info: dict) -> UpdateApplyResult:
        """Download, verify, and write an update to the inactive slot.

        Returns a typed result. No download or write happens unless the
        manager has a valid signing key and the update carries a non-empty,
        correctly sized, strictly base64-encoded signature. The signature is
        always verified against the artifact bytes before ``dd`` runs.
        """
        if not self.enabled:
            return self._fail_apply(
                UpdateError.DISABLED, self._disabled_detail_text()
            )
        if self._applying:
            return self._fail_apply(
                UpdateError.BUSY, "an update is already being applied"
            )

        url = update_info.get("url", "")
        expected_hash = str(update_info.get("sha256", "") or "").strip().lower()
        signature_value = update_info.get("signature", "")
        new_version = str(update_info.get("version", "") or "")
        expected_release_id = update_info.get("release_id")
        channel = str(update_info.get("channel") or self._config.update_channel)

        if not url:
            return self._fail_apply(
                UpdateError.INVALID_REQUEST, "update is missing URL"
            )

        legacy_signature: bytes | None = None
        envelope_payload: dict[str, Any] | None = None
        if isinstance(signature_value, dict):
            try:
                envelope_payload, _ = verify_ota_envelope(
                    signature_value,
                    public_key=self._ca_pubkey or b"",
                    algorithm=self._signing_algorithm,
                    key_id=self._key_id,
                    now=self._now(),
                    expected_sha256=expected_hash or None,
                    expected_version=new_version or None,
                    expected_release_id=(
                        str(expected_release_id) if expected_release_id else None
                    ),
                    expected_channel=channel,
                )
            except OtaEnvelopeError as error:
                return self._fail_apply(
                    self._map_envelope_error(error), error.detail
                )
            new_version = str(envelope_payload["version"])
            expected_hash = str(envelope_payload["sha256"])
            expected_release_id = str(envelope_payload["release_id"])
        elif isinstance(signature_value, str) and signature_value.strip():
            if not self._allow_legacy_raw_ed25519:
                return self._fail_apply(
                    UpdateError.SIGNATURE_LEGACY_REJECTED,
                    "legacy raw Ed25519 OTA signatures are disabled by trust policy",
                )
            if self._signing_algorithm != OTA_ED25519:
                return self._fail_apply(
                    UpdateError.SIGNATURE_LEGACY_REJECTED,
                    "legacy raw signatures are only valid for Ed25519 OTA keys",
                )
            signature, sig_error, sig_detail = self._decode_signature(signature_value)
            if sig_error is not None or signature is None:
                return self._fail_apply(
                    sig_error or UpdateError.SIGNATURE_MISSING, sig_detail
                )
            legacy_signature = signature
        else:
            return self._fail_apply(
                UpdateError.SIGNATURE_MISSING,
                "update is missing an ozma-ota-v2 signature envelope",
            )

        if not expected_hash:
            return self._fail_apply(
                UpdateError.INVALID_REQUEST, "update is missing a SHA-256 digest"
            )
        rollback = self._reject_rollback(new_version)
        if rollback is not None:
            return rollback

        self._applying = True
        tmp_path = UPDATE_TMP_PATH
        try:
            # Download to temp file
            log.info("Downloading update %s...", new_version)
            import urllib.request
            loop = asyncio.get_running_loop()
            def _download():
                urllib.request.urlretrieve(url, str(tmp_path))
            try:
                await loop.run_in_executor(None, _download)
            except Exception as e:
                return self._fail_apply(UpdateError.DOWNLOAD_FAILED, str(e))

            try:
                artifact = tmp_path.read_bytes()
            except OSError as e:
                return self._fail_apply(
                    UpdateError.DOWNLOAD_FAILED,
                    f"downloaded artifact is not readable: {e}",
                )

            # Verify SHA256 (mandatory, but not sufficient on its own).
            file_hash = hashlib.sha256(artifact).hexdigest()
            if file_hash != expected_hash:
                log.error(
                    "Hash mismatch: expected %s, got %s", expected_hash, file_hash
                )
                return self._fail_apply(
                    UpdateError.HASH_MISMATCH,
                    f"expected {expected_hash}, got {file_hash}",
                )
            log.info("SHA256 verified")

            # A v2 envelope was verified before download; its signed digest
            # and release metadata were already checked. Legacy signatures are
            # only accepted under the explicit trust-policy flag and cover the
            # raw artifact bytes.
            if legacy_signature is not None:
                if not _HAS_CRYPTO or self._ca_pubkey is None:
                    return self._fail_apply(
                        UpdateError.CRYPTO_UNAVAILABLE,
                        "Ed25519 verifier or signing key became unavailable",
                    )
                try:
                    verified = IdentityKeyPair.verify(
                        artifact, legacy_signature, self._ca_pubkey
                    )
                except Exception as e:
                    return self._fail_apply(
                        UpdateError.INTERNAL, f"Ed25519 verification error: {e}"
                    )
                if not verified:
                    return self._fail_apply(
                        UpdateError.SIGNATURE_INVALID,
                        "legacy Ed25519 signature does not match the artifact",
                    )
                log.info(
                    "Legacy raw Ed25519 signature verified under explicit policy (key %s)",
                    self._key_fingerprint(),
                )
            else:
                log.info(
                    "ozma-ota-v2 %s envelope verified (key id %s, release %s, key %s)",
                    self._signing_algorithm,
                    self._key_id,
                    expected_release_id,
                    self._key_fingerprint(),
                )

            # Write to inactive partition only after both checks pass.
            device = self._config.inactive_device
            log.info("Writing update to %s (inactive slot %s)...",
                     device, self._config.inactive_slot_name)

            def _write():
                subprocess.run(
                    ["dd", f"if={tmp_path}", f"of={device}", "bs=4M", "conv=fsync"],
                    check=True, capture_output=True,
                )
            try:
                await loop.run_in_executor(None, _write)
            except Exception as e:
                return self._fail_apply(UpdateError.WRITE_FAILED, str(e))

            # Update boot config
            inactive = self._config.inactive
            inactive.version = new_version
            inactive.image_hash = f"sha256:{file_hash}"
            inactive.installed_at = time.strftime("%Y-%m-%dT%H:%M:%S")
            inactive.boot_count_since_update = 0
            inactive.healthy = False
            inactive.pending_validation = True

            # Swap active slot
            self._config.active_slot = self._config.inactive_slot_name

            # Update syslinux DEFAULT
            self._update_syslinux(self._config.active_slot)

            save_boot_config(self._config)
            self._last_error = None
            log.info("Update applied: %s → slot %s. Reboot to activate.",
                     new_version, self._config.active_slot)

            return UpdateApplyResult(ok=True)

        except Exception as e:
            return self._fail_apply(UpdateError.INTERNAL, str(e))
        finally:
            self._applying = False
            try:
                tmp_path.unlink(missing_ok=True)
            except OSError as e:
                log.warning("Failed to remove temporary update image %s: %s",
                            tmp_path, e)

    # ── Health check ────────────────────────────────────────────────────────

    async def health_check(self) -> bool:
        """
        Post-boot health check. Called after booting into a new slot.

        If the active slot is pending validation:
          - Increment boot count
          - Wait for the controller API to respond
          - If healthy: mark slot as confirmed
          - If unhealthy after max attempts: rollback

        Returns True if healthy, False if rolled back.
        """
        active = self._config.active
        if not active.pending_validation:
            return True  # Not a new update, nothing to validate

        active.boot_count_since_update += 1
        save_boot_config(self._config)

        if active.boot_count_since_update > self._config.max_boot_attempts:
            log.error("Max boot attempts exceeded — rolling back")
            return await self.rollback()

        # Wait for the controller to come up
        log.info("Health check: waiting for controller API (attempt %d/%d)...",
                 active.boot_count_since_update, self._config.max_boot_attempts)

        import urllib.request
        for _ in range(60):  # 60 seconds max
            try:
                with urllib.request.urlopen("http://localhost:7380/api/v1/status", timeout=2) as r:
                    data = json.loads(r.read())
                    if data.get("nodes") is not None:
                        # Controller is up and responding
                        active.healthy = True
                        active.pending_validation = False
                        save_boot_config(self._config)
                        log.info("Health check PASSED — slot %s confirmed (v%s)",
                                 self._config.active_slot, active.version)
                        return True
            except Exception:
                pass
            await asyncio.sleep(1)

        log.error("Health check FAILED — controller did not respond in 60s")
        active.boot_count_since_update += 1
        save_boot_config(self._config)

        if active.boot_count_since_update >= self._config.max_boot_attempts:
            return await self.rollback()

        return False

    # ── Rollback ────────────────────────────────────────────────────────────

    async def rollback(self) -> bool:
        """Rollback to the previous slot."""
        current = self._config.active_slot
        previous = "a" if current == "b" else "b"
        previous_slot = self._config.slot_a if previous == "a" else self._config.slot_b

        if not previous_slot or not previous_slot.healthy:
            log.error("Cannot rollback — previous slot is not healthy")
            return False

        log.info("Rolling back: slot %s → slot %s (v%s)",
                 current, previous, previous_slot.version)

        self._config.active_slot = previous
        active = self._config.active
        active.pending_validation = False
        save_boot_config(self._config)
        self._update_syslinux(previous)

        # Reboot
        log.info("Rebooting into slot %s...", previous)
        subprocess.run(["reboot"], check=False)
        return True

    # ── USB update detection ────────────────────────────────────────────────

    async def check_usb_update(self) -> dict | None:
        """Check mounted USB drives for update images."""
        if not self.enabled:
            log.error(
                "Ignoring USB updates: %s", self._disabled_detail_text()
            )
            return None
        usb_paths = [Path("/media"), Path("/mnt")]
        for base in usb_paths:
            if not base.exists():
                continue
            for mount in base.iterdir():
                for img in mount.glob("ozma-update-*.img"):
                    # Found an update image
                    sig_file = img.with_suffix(".sig")
                    envelope_file = img.with_suffix(".sig.json")
                    hash_file = img.with_suffix(".sha256")

                    update_hash = ""
                    if hash_file.exists():
                        update_hash = hash_file.read_text().strip().split()[0]
                    else:
                        update_hash = hashlib.sha256(img.read_bytes()).hexdigest()

                    signature: Any = ""
                    if envelope_file.exists():
                        try:
                            signature = json.loads(envelope_file.read_text())
                        except (OSError, ValueError) as exc:
                            log.error("Invalid OTA envelope %s: %s", envelope_file, exc)
                            continue
                    elif sig_file.exists():
                        import base64
                        signature = base64.b64encode(sig_file.read_bytes()).decode()

                    # Extract version from filename: ozma-update-1.3.0.img
                    version = img.stem.replace("ozma-update-", "")

                    update: dict[str, Any] = {
                        "available": True,
                        "version": version,
                        "release_id": version,
                        "channel": self._config.update_channel,
                        "url": f"file://{img}",
                        "sha256": update_hash,
                        "signature": signature,
                        "source": "usb",
                    }
                    if isinstance(signature, dict):
                        payload = signature.get("payload", {})
                        if isinstance(payload, dict):
                            update["version"] = payload.get("version", version)
                            update["release_id"] = payload.get("release_id", version)
                    return update
        return None

    # ── Syslinux config ─────────────────────────────────────────────────────

    def _update_syslinux(self, slot: str) -> None:
        """Update syslinux DEFAULT to boot the given slot."""
        if not SYSLINUX_CFG.exists():
            return
        try:
            # Remount boot partition read-write
            subprocess.run(["mount", "-o", "remount,rw", "/boot"],
                           capture_output=True, check=False)

            cfg = SYSLINUX_CFG.read_text()
            cfg = cfg.replace("DEFAULT ozma-a", f"DEFAULT ozma-{slot}")
            cfg = cfg.replace("DEFAULT ozma-b", f"DEFAULT ozma-{slot}")
            SYSLINUX_CFG.write_text(cfg)

            # Remount boot partition read-only
            subprocess.run(["mount", "-o", "remount,ro", "/boot"],
                           capture_output=True, check=False)

            log.info("Syslinux DEFAULT → ozma-%s", slot)
        except Exception as e:
            log.error("Failed to update syslinux: %s", e)

    # ── Status ──────────────────────────────────────────────────────────────

    def status(self) -> dict:
        return {
            "enabled": self.enabled,
            "disabled_reason": (
                self._disabled_reason.value if self._disabled_reason else None
            ),
            "disabled_detail": self._disabled_detail,
            "signing_key_fingerprint": self._key_fingerprint(),
            "signing_algorithm": self._signing_algorithm,
            "signing_key_id": self._key_id,
            "allow_legacy_raw_ed25519": self._allow_legacy_raw_ed25519,
            "last_error": self._last_error.value if self._last_error else None,
            "active_slot": self._config.active_slot,
            "current_version": self._config.active.version,
            "slot_a": self._config.slot_a.to_dict() if self._config.slot_a else {},
            "slot_b": self._config.slot_b.to_dict() if self._config.slot_b else {},
            "update_channel": self._config.update_channel,
            "applying": self._applying,
        }

    async def check_loop(self) -> None:
        """Poll for updates every hour."""
        if not self.enabled:
            log.error(
                "Update checker not started: %s", self._disabled_detail_text()
            )
            return
        while True:
            await asyncio.sleep(3600)
            result = await self.check_for_update()
            if result.available:
                update = result.update or {}
                log.info("Update available: %s", update.get("version"))

    def set_channel(self, channel: str) -> None:
        if channel in ("stable", "beta", "nightly"):
            self._config.update_channel = channel
            save_boot_config(self._config)


# ── CLI for health-check (called from init script) ─────────────────────────

def main():
    """Standalone health check — called from init system on boot."""
    import argparse
    p = argparse.ArgumentParser()
    p.add_argument("--health-check", action="store_true")
    args = p.parse_args()

    logging.basicConfig(level=logging.INFO, format="%(levelname)s %(name)s: %(message)s")

    if args.health_check:
        mgr = UpdateManager()
        asyncio.run(mgr.health_check())


if __name__ == "__main__":
    main()
