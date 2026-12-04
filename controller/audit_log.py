# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
Compliance audit logging — unified access trail for regulated environments.

Combines all observation channels into a tamper-evident audit log:
  - HID events (what was typed/clicked, timestamped)
  - Display state (OCR snapshots at configurable intervals)
  - Serial console output (kernel messages, login events)
  - Session recordings (video files with timestamps)
  - Scenario switches (who switched, when, from/to)
  - Power events (on/off/reset/cycle)
  - Sensor data (environmental conditions during access)
  - Metric snapshots (system state at each event)

Compliance targets:
  HIPAA   — access to medical systems must be logged
  SOX     — financial system access audit trail
  PCI-DSS — cardholder data environment access logging
  NIST    — federal system access monitoring
  ISO27001 — information security event logging

The audit log is:
  - Append-only (no modification of past entries)
  - Timestamped (monotonic + wall clock)
  - Hashchained (each entry includes hash of previous — tamper detection)
  - Exportable (JSON lines, syslog, or direct to SIEM)

Integrity format (v2):
  - Every persisted field (version, algorithm, timestamp, type, source,
    severity, data, prev_hash) is part of a canonical JSON preimage.
  - The digest is the full 256-bit SHA-256, or HMAC-SHA-256 when a key is
    configured through ``OZMA_AUDIT_HMAC_KEY_FILE``.
  - A per-file sidecar (``audit-YYYYMMDD.head.json``) records the head hash,
    byte size, entry count and keying mode so restarts continue the chain and
    truncation/re-chaining is detectable.
  - Daily files are created mode 0600 in a mode 0700 directory. Appends are
    single ``O_APPEND`` writes followed by ``fsync``; state updates use
    write-temp/fsync/``os.replace``.

Legacy v1 files (32-hex truncated SHA-256, severity and prev_hash omitted)
remain verifiable. They are reported as legacy; only v2 entries authenticate
all fields. A v1 chain cannot detect a full-file re-chain.

Storage: local JSONL files + optional real-time export to syslog/SIEM.
Retention: configurable (default 90 days).
"""

from __future__ import annotations

import asyncio
import hashlib
import hmac
import json
import logging
import os
import stat
import tempfile
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

log = logging.getLogger("ozma.audit")

AUDIT_DIR = Path(__file__).parent / "audit_logs"

GENESIS = "genesis"
ENTRY_VERSION = 2
STATE_VERSION = 1
ALG_SHA256 = "sha256"
ALG_HMAC_SHA256 = "hmac-sha256"
MODE_UNKEYED = "unkeyed"
MODE_KEYED = "keyed"
HMAC_KEY_ENV = "OZMA_AUDIT_HMAC_KEY_FILE"
MIN_HMAC_KEY_BYTES = 32


class AuditIntegrityError(RuntimeError):
    """The audit chain cannot be trusted or cannot be extended safely."""


class AuditConfigError(RuntimeError):
    """Audit HMAC key configuration is missing, unsafe or invalid."""


def _canonical_json(value: Any) -> str:
    """Deterministic JSON used for hashes and persisted state."""
    return json.dumps(
        value,
        sort_keys=True,
        separators=(",", ":"),
        ensure_ascii=False,
        allow_nan=False,
    )


def _legacy_hash(timestamp: Any, event_type: Any, source: Any,
                 data: Any, prev_hash: str) -> str:
    """Reproduce the v1 hash exactly, including its 128-bit truncation."""
    content = (
        f"{timestamp}:{event_type}:{source}:"
        f"{json.dumps(data, sort_keys=True)}:{prev_hash}"
    )
    return hashlib.sha256(content.encode()).hexdigest()[:32]


def _key_id(key: bytes | None) -> str | None:
    if key is None:
        return None
    return hashlib.sha256(b"ozma-audit-key-id:" + key).hexdigest()[:16]


def _state_path(log_path: Path) -> Path:
    return log_path.with_name(f"{log_path.stem}.head.json")


def _state_mac(state: dict[str, Any], key: bytes) -> str:
    payload = {k: v for k, v in state.items() if k != "mac"}
    return hmac.new(
        key, _canonical_json(payload).encode("utf-8"), hashlib.sha256
    ).hexdigest()


def _atomic_write(path: Path, data: bytes, mode: int = 0o600) -> None:
    """Write *data* to *path* via a 0600 temp file and atomic replace."""
    descriptor, temporary = tempfile.mkstemp(
        dir=str(path.parent), prefix=f".{path.name}.", suffix=".tmp"
    )
    try:
        os.fchmod(descriptor, mode)
        with os.fdopen(descriptor, "wb") as handle:
            descriptor = -1
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
        os.chmod(path, mode)
        _fsync_directory(path.parent)
    except BaseException:
        if descriptor >= 0:
            try:
                os.close(descriptor)
            except OSError:
                pass
        try:
            os.unlink(temporary)
        except OSError:
            pass
        raise


def _fsync_directory(directory: Path) -> None:
    """Best-effort directory fsync so renames survive a power loss."""
    flags = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0)
    try:
        descriptor = os.open(directory, flags)
    except OSError:
        return
    try:
        os.fsync(descriptor)
    except OSError:
        pass
    finally:
        os.close(descriptor)


@dataclass
class AuditEntry:
    """A single audit log entry."""
    timestamp: float
    event_type: str          # hid, ocr, serial, scenario, power, login, sensor, recording
    source: str              # node_id or "controller"
    severity: str = "info"   # info, warning, error, critical
    data: dict = field(default_factory=dict)
    prev_hash: str = ""      # Hash of previous entry (chain)
    entry_hash: str = ""     # Hash of this entry
    version: int = ENTRY_VERSION
    algorithm: str = ALG_SHA256

    def canonical_payload(self) -> dict[str, Any]:
        """Every persisted field except the hash itself.

        Deriving the preimage from this mapping (rather than a hand-built
        f-string) ensures new persisted fields cannot accidentally be omitted
        from authentication.
        """
        return {
            "v": self.version,
            "alg": self.algorithm,
            "ts": self.timestamp,
            "type": self.event_type,
            "source": self.source,
            "severity": self.severity,
            "data": self.data,
            "prev_hash": self.prev_hash,
        }

    def compute_hash(self, key: bytes | None = None) -> str:
        self.algorithm = ALG_HMAC_SHA256 if key is not None else ALG_SHA256
        encoded = _canonical_json(self.canonical_payload()).encode("utf-8")
        if key is not None:
            self.entry_hash = hmac.new(
                key, encoded, hashlib.sha256
            ).hexdigest()
        else:
            self.entry_hash = hashlib.sha256(encoded).hexdigest()
        return self.entry_hash

    def to_dict(self) -> dict[str, Any]:
        persisted = self.canonical_payload()
        persisted["hash"] = self.entry_hash
        return persisted

    def to_jsonl(self) -> str:
        return _canonical_json(self.to_dict())


class AuditLogger:
    """
    Append-only, hashchained audit logger for compliance.

    All ozma events funnel through here when audit mode is enabled.

    A single writer per audit directory is supported. A file writer without
    the HMAC key can still delete, append or replace whole audit files; the
    keyed mode protects in-place modification, truncation and re-chaining
    relative to the persisted keyed head state. External head anchoring or
    remote log shipping is required to detect wholesale file replacement.
    """

    def __init__(self, enabled: bool = True, retention_days: int = 90,
                 audit_dir: Path | str | None = None) -> None:
        self._enabled = enabled
        self._retention_days = retention_days
        self._audit_dir = Path(audit_dir) if audit_dir is not None else AUDIT_DIR
        self._prev_hash = GENESIS
        self._fd: int | None = None
        self._path: Path | None = None
        self._date_str: str | None = None
        self._state: dict[str, Any] | None = None
        self._entry_count = 0
        self._hmac_key: bytes | None = None
        self._key_loaded = False
        self._lock = threading.RLock()
        self._syslog_exporter = None  # Set externally for SIEM forwarding

    # ── Lifecycle ────────────────────────────────────────────────────────────

    async def start(self) -> None:
        if not self._enabled:
            return
        with self._lock:
            self._ensure_open()
        mode = "HMAC-SHA-256 keyed" if self._hmac_key else (
            "UNKEYED SHA-256 (set OZMA_AUDIT_HMAC_KEY_FILE to enable HMAC)"
        )
        log.info(
            "Audit logging enabled (%s, retention: %d days)",
            mode, self._retention_days,
        )
        # Prune old logs
        self._prune()

    async def stop(self) -> None:
        with self._lock:
            self._close_locked()

    @property
    def enabled(self) -> bool:
        return self._enabled

    @property
    def keyed(self) -> bool:
        return self._hmac_key is not None

    @property
    def current_path(self) -> Path | None:
        return self._path

    # ── Persistence ──────────────────────────────────────────────────────────

    def _load_hmac_key(self) -> bytes | None:
        raw_path = os.environ.get(HMAC_KEY_ENV, "").strip()
        if not raw_path:
            self._hmac_key = None
            self._key_loaded = True
            return None

        key_path = Path(raw_path)
        flags = os.O_RDONLY | getattr(os, "O_CLOEXEC", 0)
        flags |= getattr(os, "O_NOFOLLOW", 0)
        try:
            descriptor = os.open(key_path, flags)
        except OSError as exc:
            raise AuditConfigError(
                f"audit HMAC key file {key_path} is unavailable: {exc}"
            ) from exc
        try:
            metadata = os.fstat(descriptor)
            if not stat.S_ISREG(metadata.st_mode):
                raise AuditConfigError(
                    f"audit HMAC key file {key_path} is not a regular file"
                )
            if stat.S_IMODE(metadata.st_mode) & 0o077:
                raise AuditConfigError(
                    f"audit HMAC key file {key_path} must be mode 0600 "
                    "(not group/other accessible)"
                )
            if metadata.st_size > 65536:
                raise AuditConfigError(
                    f"audit HMAC key file {key_path} is too large"
                )
            data = os.read(descriptor, 65536)
        finally:
            os.close(descriptor)

        if len(data) < MIN_HMAC_KEY_BYTES:
            raise AuditConfigError(
                f"audit HMAC key file {key_path} must contain at least "
                f"{MIN_HMAC_KEY_BYTES} bytes"
            )
        self._hmac_key = data
        self._key_loaded = True
        return data

    def _prepare_directory(self) -> None:
        self._audit_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        metadata = self._audit_dir.lstat()
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
            raise AuditConfigError(
                f"audit directory {self._audit_dir} is not a safe directory"
            )
        try:
            os.chmod(self._audit_dir, 0o700)
        except OSError:
            log.warning("Could not enforce 0700 on %s", self._audit_dir)

    def _ensure_open(self) -> None:
        if not self._enabled:
            return
        if not self._key_loaded:
            self._load_hmac_key()
        self._prepare_directory()
        date_str = time.strftime("%Y%m%d")
        if self._fd is not None and self._date_str == date_str:
            return
        if self._fd is not None:
            self._close_locked()
        self._open_date_locked(date_str)

    def _open_date_locked(self, date_str: str) -> None:
        path = self._audit_dir / f"audit-{date_str}.jsonl"
        state_path = _state_path(path)
        entries = self._read_entries(path) if path.exists() else []
        stored_state: dict[str, Any] | None = None
        if state_path.exists():
            stored_state = self._read_state(state_path)

        key = self._hmac_key
        verification = self._verify_entries(
            entries, stored_state, key, path=path, state_path=state_path
        )
        if not verification["ok"]:
            reason = verification.get("reason") or "audit chain verification failed"
            raise AuditIntegrityError(
                f"refusing to append to untrusted audit log {path}: {reason}"
            )

        verification_state = self._verification_state(entries, stored_state, key)
        if stored_state is None:
            mode = MODE_KEYED if key is not None else MODE_UNKEYED
            keyed_from = verification_state["keyed_from"]
            if mode == MODE_KEYED and keyed_from is None:
                # No keyed entries yet: the keyed prefix begins with the next
                # append. Existing legacy/unkeyed entries stay verifiable under
                # their original algorithm and cannot be silently downgraded
                # after this boundary is persisted.
                keyed_from = len(entries)
        else:
            mode = (
                MODE_KEYED
                if stored_state.get("mode") == MODE_KEYED or key is not None
                else MODE_UNKEYED
            )
            if mode == MODE_KEYED and stored_state.get("mode") != MODE_KEYED:
                # Explicit, recorded upgrade from an unkeyed/legacy prefix.
                keyed_from = len(entries)
            else:
                keyed_from = stored_state.get("keyed_from")
        if mode == MODE_KEYED and key is None:
            raise AuditIntegrityError(
                f"audit log {path} is keyed but {HMAC_KEY_ENV} is not configured"
            )

        head = entries[-1]["hash"] if entries else GENESIS
        size = path.stat().st_size if path.exists() else 0
        state = {
            "v": STATE_VERSION,
            "file": path.name,
            "genesis": GENESIS,
            "size": size,
            "entries": len(entries),
            "head": head,
            "mode": mode,
            "keyed_from": keyed_from,
            "key_id": _key_id(key) if mode == MODE_KEYED else None,
        }
        _atomic_write(state_path, self._state_bytes(state, key), 0o600)

        flags = os.O_WRONLY | os.O_CREAT | os.O_APPEND
        flags |= getattr(os, "O_CLOEXEC", 0)
        flags |= getattr(os, "O_NOFOLLOW", 0)
        try:
            descriptor = os.open(path, flags, 0o600)
        except OSError as exc:
            raise AuditIntegrityError(
                f"could not open audit log {path}: {exc}"
            ) from exc
        try:
            metadata = os.fstat(descriptor)
            if not stat.S_ISREG(metadata.st_mode):
                raise AuditIntegrityError(
                    f"audit log {path} is not a regular file"
                )
            os.fchmod(descriptor, 0o600)
        except BaseException:
            os.close(descriptor)
            raise

        self._fd = descriptor
        self._path = path
        self._date_str = date_str
        self._state = state
        self._prev_hash = head
        self._entry_count = len(entries)

    def _close_locked(self) -> None:
        if self._fd is not None:
            try:
                os.close(self._fd)
            finally:
                self._fd = None

    def _state_bytes(self, state: dict[str, Any], key: bytes | None) -> bytes:
        payload = dict(state)
        if payload.get("mode") == MODE_KEYED:
            if key is None:
                raise AuditIntegrityError(
                    "refusing to persist keyed audit state without the HMAC key"
                )
            payload["mac"] = _state_mac(payload, key)
        else:
            payload.pop("mac", None)
        return (_canonical_json(payload) + "\n").encode("utf-8")

    def _persist_state_locked(self) -> None:
        if self._state is None or self._path is None:
            return
        state_path = _state_path(self._path)
        _atomic_write(
            state_path, self._state_bytes(self._state, self._hmac_key), 0o600
        )

    def _read_entries(self, path: Path) -> list[dict[str, Any]]:
        try:
            raw = path.read_bytes()
        except OSError as exc:
            raise AuditIntegrityError(
                f"could not read audit log {path}: {exc}"
            ) from exc
        if not raw:
            return []
        if not raw.endswith(b"\n"):
            raise AuditIntegrityError(
                f"audit log {path} ends with a partial entry"
            )
        entries: list[dict[str, Any]] = []
        for line_number, line in enumerate(raw.splitlines(), start=1):
            if not line.strip():
                raise AuditIntegrityError(
                    f"audit log {path} has a blank line at {line_number}"
                )
            try:
                entry = json.loads(line)
            except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                raise AuditIntegrityError(
                    f"audit log {path} has invalid JSON at line {line_number}: {exc}"
                ) from exc
            if not isinstance(entry, dict):
                raise AuditIntegrityError(
                    f"audit log {path} line {line_number} is not an object"
                )
            entries.append(entry)
        return entries

    def _read_state(self, state_path: Path) -> dict[str, Any]:
        try:
            raw = state_path.read_bytes()
            state = json.loads(raw)
        except (OSError, UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise AuditIntegrityError(
                f"audit head state {state_path} is unreadable: {exc}"
            ) from exc
        if not isinstance(state, dict):
            raise AuditIntegrityError(
                f"audit head state {state_path} is not an object"
            )
        if state.get("v") != STATE_VERSION:
            raise AuditIntegrityError(
                f"audit head state {state_path} has unsupported version "
                f"{state.get('v')!r}"
            )
        if state.get("mode") not in (MODE_UNKEYED, MODE_KEYED):
            raise AuditIntegrityError(
                f"audit head state {state_path} has invalid mode "
                f"{state.get('mode')!r}"
            )
        return state

    # ── Logging ──────────────────────────────────────────────────────────────

    def log_event(self, event_type: str, source: str, data: dict,
                  severity: str = "info") -> None:
        """Log an audit event."""
        if not self._enabled:
            return

        with self._lock:
            self._ensure_open()
            if self._fd is None or self._path is None or self._state is None:
                log.error("Audit logger has no open file; event %s dropped",
                          event_type)
                return

            entry = AuditEntry(
                timestamp=time.time(),
                event_type=event_type,
                source=source,
                severity=severity,
                data=data,
                prev_hash=self._prev_hash,
            )
            entry.compute_hash(self._hmac_key)
            payload = (entry.to_jsonl() + "\n").encode("utf-8")

            # One O_APPEND write for the whole record, then fsync before the
            # head state is advanced. Readers never observe a torn line from
            # this process, and a crash leaves either a complete record with
            # stale head state or no record at all.
            written = 0
            while written < len(payload):
                count = os.write(self._fd, payload[written:])
                if count <= 0:
                    raise AuditIntegrityError(
                        f"short write to audit log {self._path}"
                    )
                written += count
            os.fsync(self._fd)

            self._prev_hash = entry.entry_hash
            self._entry_count += 1
            self._state.update({
                "size": os.fstat(self._fd).st_size,
                "entries": self._entry_count,
                "head": entry.entry_hash,
            })
            self._persist_state_locked()

        # Forward to syslog if configured
        if self._syslog_exporter:
            asyncio.create_task(
                self._syslog_exporter.export_alert({
                    "severity": severity,
                    "description": f"audit:{event_type}",
                    "match_text": json.dumps(data)[:500],
                }),
            )

    def log_messaging_event(self, direction: str, channel: str, sender: str,
                           message_hash: str, data: dict = None) -> None:
        """Log messaging events when MESSAGING_AUDIT is enabled."""
        if not self._enabled or os.getenv("MESSAGING_AUDIT") != "1":
            return

        event_data = {
            "channel": channel,
            "sender": sender,
            "message_hash": message_hash,
            "direction": direction
        }
        if data:
            event_data["data"] = data

        self.log_event("messaging.message", "messaging_bridge", event_data, "info")

    def log_webhook_event(self, channel: str, sender: str, body_hash: str) -> None:
        """Log webhook events when MESSAGING_AUDIT is enabled."""
        if not self._enabled or os.getenv("MESSAGING_AUDIT") != "1":
            return

        event_data = {
            "channel": channel,
            "sender": sender,
            "message_hash": body_hash
        }
        self.log_event("messaging.webhook", "messaging_bridge", event_data, "info")

    # Convenience methods for common event types
    def log_scenario_switch(self, from_id: str, to_id: str, source: str = "controller") -> None:
        self.log_event("scenario", source, {"from": from_id, "to": to_id})

    def log_power_action(self, node_id: str, action: str) -> None:
        self.log_event("power", node_id, {"action": action}, severity="warning")

    def log_hid_session(self, node_id: str, duration_s: float, keystrokes: int) -> None:
        self.log_event("hid_session", node_id, {
            "duration_s": round(duration_s, 1), "keystrokes": keystrokes,
        })

    def log_serial_alert(self, console_id: str, severity: str, text: str) -> None:
        self.log_event("serial", console_id, {"text": text[:500]}, severity=severity)

    def log_ocr_trigger(self, source_id: str, pattern_id: str, text: str) -> None:
        self.log_event("ocr_trigger", source_id, {
            "pattern": pattern_id, "text": text[:500],
        }, severity="warning")

    def log_login_detected(self, node_id: str, method: str = "ocr") -> None:
        self.log_event("login", node_id, {"method": method})

    def log_recording_start(self, source_id: str, filename: str) -> None:
        self.log_event("recording", source_id, {"action": "start", "file": filename})

    def log_recording_stop(self, source_id: str, filename: str, duration_s: float) -> None:
        self.log_event("recording", source_id, {
            "action": "stop", "file": filename, "duration_s": round(duration_s, 1),
        })

    # ── Query and verification ───────────────────────────────────────────────

    def get_recent(self, lines: int = 100) -> list[dict]:
        """Read recent entries from today's log."""
        path = self._path
        if path is None or self._date_str != time.strftime("%Y%m%d"):
            path = self._audit_dir / f"audit-{time.strftime('%Y%m%d')}.jsonl"
        if not path.exists():
            return []
        all_lines = path.read_text().strip().splitlines()
        recent = all_lines[-lines:]
        return [json.loads(line) for line in recent]

    def verify_chain(self, path: Path | str | None = None, *,
                     key: bytes | None = None) -> dict[str, Any]:
        """Verify the complete hash chain of a daily audit log.

        The whole file is checked from its genesis anchor. When the per-file
        head sidecar is present, its head hash, size and entry count are
        compared with the file, so prefix/tail truncation and whole-file
        re-chaining are detected. Keyed sidecars are HMAC-authenticated and a
        keyed chain is never accepted as unkeyed.
        """
        with self._lock:
            log_path = Path(path) if path is not None else self._path
            if log_path is None:
                log_path = (
                    self._audit_dir
                    / f"audit-{time.strftime('%Y%m%d')}.jsonl"
                )
            if key is None and self._key_loaded:
                key = self._hmac_key
            elif key is None and not self._key_loaded:
                try:
                    key = self._load_hmac_key()
                except AuditConfigError as exc:
                    return self._failed_verification(
                        log_path, f"audit key configuration error: {exc}"
                    )

            if not log_path.exists():
                return {
                    "ok": True, "entries": 0, "broken_at": None,
                    "reason": None, "truncated": False,
                    "head_verified": False, "state_stale": False,
                    "keyed": key is not None, "legacy": False,
                    "legacy_boundaries": 0, "keyed_from": None,
                    "file": str(log_path),
                    "warning": self._unkeyed_warning(key),
                }

            state_path = _state_path(log_path)
            try:
                entries = self._read_entries(log_path)
            except AuditIntegrityError as exc:
                return self._failed_verification(log_path, str(exc))
            try:
                state = self._read_state(state_path) if state_path.exists() else None
            except AuditIntegrityError as exc:
                return self._failed_verification(log_path, str(exc))

            result = self._verify_entries(
                entries, state, key, path=log_path, state_path=state_path
            )
            result["file"] = str(log_path)
            warning = self._unkeyed_warning(key)
            if result.get("warning") and warning:
                result["warning"] = f"{result['warning']}; {warning}"
            else:
                result["warning"] = warning or result.get("warning")
            return result

    def _failed_verification(self, path: Path, reason: str) -> dict[str, Any]:
        return {
            "ok": False, "entries": 0, "broken_at": None,
            "reason": reason, "truncated": False,
            "head_verified": False, "state_stale": False,
            "keyed": self._hmac_key is not None, "legacy": False,
            "legacy_boundaries": 0, "keyed_from": None,
            "file": str(path), "warning": self._unkeyed_warning(self._hmac_key),
        }

    @staticmethod
    def _unkeyed_warning(key: bytes | None) -> str | None:
        if key is not None:
            return None
        return (
            "audit chain is unkeyed (SHA-256 only); a writer with file access "
            "can re-chain it. Configure OZMA_AUDIT_HMAC_KEY_FILE for HMAC mode."
        )

    def _verification_state(self, entries: list[dict[str, Any]],
                            state: dict[str, Any] | None,
                            key: bytes | None) -> dict[str, Any]:
        if state is not None:
            if state.get("mode") == MODE_KEYED:
                keyed_from = state.get("keyed_from")
                return {
                    "keyed": True,
                    "keyed_from": keyed_from if isinstance(keyed_from, int) else 0,
                }
            return {"keyed": False, "keyed_from": None}
        first_keyed = next(
            (i for i, entry in enumerate(entries)
             if entry.get("alg") == ALG_HMAC_SHA256), None
        )
        if first_keyed is not None:
            return {"keyed": True, "keyed_from": first_keyed}
        if key is not None and any(
            entry.get("v") == ENTRY_VERSION for entry in entries
        ):
            # A v2 chain always has keyed sidecar state when produced with a
            # key. Missing state here is a downgrade attempt, not a legacy log.
            return {"keyed": False, "keyed_from": None}
        return {"keyed": False, "keyed_from": None}

    def _verify_entries(self, entries: list[dict[str, Any]],
                        state: dict[str, Any] | None,
                        key: bytes | None, *, path: Path | None = None,
                        state_path: Path | None = None) -> dict[str, Any]:
        warnings: list[str] = []
        legacy_boundaries = 0
        legacy_seen = False
        broken_at: int | None = None
        reason: str | None = None
        head_verified = False
        truncated = False
        state_stale = False

        inferred = self._verification_state(entries, state, key)
        keyed = bool(inferred["keyed"])
        keyed_from = inferred["keyed_from"]

        if state is not None and state.get("mode") == MODE_KEYED:
            if key is None:
                return self._verification_result(
                    False, entries, 0, "audit chain is keyed but no HMAC key "
                    f"is configured ({HMAC_KEY_ENV})", False, False, False,
                    True, legacy_seen, legacy_boundaries, keyed_from, warnings,
                )
            expected_mac = state.get("mac")
            if not isinstance(expected_mac, str) or not hmac.compare_digest(
                expected_mac, _state_mac(state, key)
            ):
                return self._verification_result(
                    False, entries, 0,
                    "audit head state authentication failed "
                    "(wrong key or tampered state)",
                    False, False, False, True, legacy_seen,
                    legacy_boundaries, keyed_from, warnings,
                )
            if state.get("key_id") != _key_id(key):
                return self._verification_result(
                    False, entries, 0, "audit HMAC key does not match keyed state",
                    False, False, False, True, legacy_seen,
                    legacy_boundaries, keyed_from, warnings,
                )
            if path is not None and state.get("file") != path.name:
                return self._verification_result(
                    False, entries, 0,
                    "audit head state belongs to a different file",
                    False, False, False, True, legacy_seen,
                    legacy_boundaries, keyed_from, warnings,
                )
            if not isinstance(keyed_from, int) or keyed_from < 0:
                return self._verification_result(
                    False, entries, 0, "audit head state has invalid keyed_from",
                    False, False, False, True, legacy_seen,
                    legacy_boundaries, keyed_from, warnings,
                )
        elif state is not None:
            if keyed:
                return self._verification_result(
                    False, entries, 0,
                    "keyed audit entries found with an unkeyed head state "
                    "(possible downgrade)",
                    False, False, False, True, legacy_seen,
                    legacy_boundaries, keyed_from, warnings,
                )
            if key is not None:
                warnings.append(
                    "key configured but stored chain mode is unkeyed; "
                    "append will upgrade it"
                )

        if state is None:
            warnings.append(
                "no head state file; truncation and whole-file re-chaining "
                "cannot be detected"
            )
            if key is not None and any(
                entry.get("v") == ENTRY_VERSION for entry in entries
            ) and keyed_from is None:
                return self._verification_result(
                    False, entries, 0,
                    "v2 audit chain has no keyed state while an HMAC key is "
                    "configured (possible downgrade)",
                    False, False, False, False, legacy_seen,
                    legacy_boundaries, keyed_from, warnings,
                )
            if keyed and key is None:
                return self._verification_result(
                    False, entries, 0, "keyed audit entries found but no HMAC "
                    "key is configured", False, False, False, True,
                    legacy_seen, legacy_boundaries, keyed_from, warnings,
                )

        # Size and entry-count checks are done before the walk so truncation
        # is reported even when the surviving prefix is internally consistent.
        actual_size = 0
        if path is not None and path.exists():
            actual_size = path.stat().st_size
            try:
                mode = stat.S_IMODE(path.stat().st_mode)
                if mode & 0o077:
                    warnings.append(
                        f"audit log mode is {oct(mode)}; expected 0600"
                    )
            except OSError:
                pass
        if state is not None:
            state_size = state.get("size")
            state_entries = state.get("entries")
            if isinstance(state_size, int) and actual_size < state_size:
                truncated = True
            elif isinstance(state_size, int) and actual_size > state_size:
                state_stale = True
                warnings.append(
                    "audit head state is behind the log (possible crash after "
                    "append); full chain will be re-verified"
                )
            if isinstance(state_entries, int) and len(entries) < state_entries:
                truncated = True
            elif isinstance(state_entries, int) and len(entries) > state_entries:
                state_stale = True
                warnings.append("audit head state entry count is behind the log")
        if state_path is not None and state_path.exists():
            try:
                state_mode = stat.S_IMODE(state_path.stat().st_mode)
                if state_mode & 0o077:
                    warnings.append(
                        f"audit head state mode is {oct(state_mode)}; expected 0600"
                    )
            except OSError:
                pass
        if truncated:
            return self._verification_result(
                False, entries, 0, "audit log is shorter than persisted head "
                "state (truncated)", True, False, state_stale, keyed,
                legacy_seen, legacy_boundaries, keyed_from, warnings,
            )

        prev_hash = GENESIS
        for index, entry in enumerate(entries):
            timestamp = entry.get("ts")
            event_type = entry.get("type")
            source = entry.get("source")
            data = entry.get("data")
            stored_hash = entry.get("hash")
            if (timestamp is None or event_type is None or source is None
                    or data is None or not isinstance(stored_hash, str)):
                broken_at = index
                reason = "audit entry is missing required fields"
                break

            is_v2 = "v" in entry or "prev_hash" in entry
            if is_v2:
                legacy = False
                unexpected = set(entry) - {
                    "v", "alg", "ts", "type", "source", "severity",
                    "data", "prev_hash", "hash",
                }
                if unexpected:
                    broken_at = index
                    reason = (
                        "audit v2 entry contains unexpected fields: "
                        + ", ".join(sorted(unexpected))
                    )
                    break
                if entry.get("v") != ENTRY_VERSION:
                    broken_at = index
                    reason = f"unsupported audit entry version {entry.get('v')!r}"
                    break
                if "severity" not in entry:
                    broken_at = index
                    reason = "audit v2 entry is missing severity"
                    break
                if index == 0:
                    if entry.get("prev_hash") != GENESIS:
                        broken_at = index
                        reason = (
                            "audit chain does not start at genesis "
                            "(prefix truncation or missing first entry)"
                        )
                        break
                elif entry.get("prev_hash") != entries[index - 1].get("hash"):
                    broken_at = index
                    reason = "audit chain prev_hash does not match previous entry"
                    break

                algorithm = entry.get("alg")
                canonical = {
                    "v": entry.get("v"),
                    "alg": algorithm,
                    "ts": timestamp,
                    "type": event_type,
                    "source": source,
                    "severity": entry.get("severity"),
                    "data": data,
                    "prev_hash": entry.get("prev_hash"),
                }
                encoded = _canonical_json(canonical).encode("utf-8")
                if algorithm == ALG_HMAC_SHA256:
                    if key is None:
                        broken_at = index
                        reason = (
                            "keyed audit entry found but no HMAC key is "
                            f"configured ({HMAC_KEY_ENV})"
                        )
                        break
                    if keyed_from is not None and index < keyed_from:
                        broken_at = index
                        reason = (
                            "keyed audit entry appears before recorded keyed "
                            "boundary"
                        )
                        break
                    expected = hmac.new(
                        key, encoded, hashlib.sha256
                    ).hexdigest()
                elif algorithm == ALG_SHA256:
                    if keyed and keyed_from is not None and index >= keyed_from:
                        broken_at = index
                        reason = (
                            "audit chain downgraded to unkeyed SHA-256 after "
                            "keyed state"
                        )
                        break
                    expected = hashlib.sha256(encoded).hexdigest()
                else:
                    broken_at = index
                    reason = f"unsupported audit algorithm {algorithm!r}"
                    break
                if not hmac.compare_digest(expected, stored_hash):
                    broken_at = index
                    reason = "audit entry hash mismatch (field tampering)"
                    break
            else:
                legacy = True
                legacy_seen = True
                expected_prev = GENESIS if index == 0 else entries[index - 1].get("hash")
                expected = _legacy_hash(
                    timestamp, event_type, source, data, expected_prev or ""
                )
                if hmac.compare_digest(expected, stored_hash):
                    pass
                elif index > 0:
                    genesis_hash = _legacy_hash(
                        timestamp, event_type, source, data, GENESIS
                    )
                    if hmac.compare_digest(genesis_hash, stored_hash):
                        # v1 reset to genesis on every process start. The
                        # original prev_hash was not persisted, so a genesis
                        # preimage distinguishes a restart boundary from a
                        # broken link. It cannot authenticate the prefix.
                        legacy_boundaries += 1
                    else:
                        broken_at = index
                        reason = "legacy audit entry hash mismatch"
                        break
                else:
                    broken_at = index
                    reason = "legacy audit entry does not start at genesis"
                    break

            prev_hash = stored_hash

        if reason is None and state is not None:
            actual_size = path.stat().st_size if path is not None and path.exists() else actual_size
            if not state_stale:
                if isinstance(state.get("size"), int) and actual_size != state["size"]:
                    broken_at = None
                    reason = "audit log size does not match persisted head state"
                elif (isinstance(state.get("entries"), int)
                      and len(entries) != state["entries"]):
                    broken_at = None
                    reason = "audit entry count does not match persisted head state"
                elif entries and state.get("head") != entries[-1].get("hash"):
                    broken_at = None
                    reason = (
                        "audit head hash does not match persisted head state "
                        "(log re-chained or rewritten)"
                    )
                else:
                    head_verified = True
            else:
                state_entries = state.get("entries")
                prefix_intact = (
                    (
                        state_entries == 0
                        and state.get("head") == GENESIS
                    )
                    or (
                        isinstance(state_entries, int)
                        and 0 < state_entries <= len(entries)
                        and entries[state_entries - 1].get("hash")
                        == state.get("head")
                    )
                )
                if not prefix_intact:
                    broken_at = None
                    reason = (
                        "audit head state is stale but its persisted head is "
                        "not at the recorded position (log re-chained or "
                        "rewritten)"
                    )
                else:
                    warnings.append(
                        "head state was stale; verified the recorded prefix and "
                        "accepted the appended tail"
                    )
                    head_verified = False

        if legacy_seen:
            warnings.append(
                "legacy v1 entries authenticate ts/type/source/data/prev only; "
                "their severity and prev_hash were not persisted in the hash"
            )

        ok = broken_at is None and reason is None
        return self._verification_result(
            ok, entries, broken_at, reason, truncated, head_verified,
            state_stale, keyed, legacy_seen, legacy_boundaries, keyed_from,
            warnings,
        )

    @staticmethod
    def _verification_result(ok: bool, entries: list[dict[str, Any]],
                             broken_at: int | None, reason: str | None,
                             truncated: bool, head_verified: bool,
                             state_stale: bool, keyed: bool, legacy: bool,
                             legacy_boundaries: int, keyed_from: int | None,
                             warnings: list[str]) -> dict[str, Any]:
        return {
            "ok": ok,
            "entries": len(entries),
            "broken_at": broken_at,
            "reason": reason,
            "truncated": truncated,
            "head_verified": head_verified,
            "state_stale": state_stale,
            "keyed": keyed,
            "legacy": legacy,
            "legacy_boundaries": legacy_boundaries,
            "keyed_from": keyed_from,
            "warnings": warnings,
        }

    def status(self) -> dict[str, Any]:
        """Compact integrity status for compliance/reporting callers."""
        verification = self.verify_chain()
        return {
            "enabled": self._enabled,
            "keyed": verification.get("keyed", False),
            "chain_valid": verification.get("ok", False),
            "total_entries": verification.get("entries", 0),
            "file": verification.get("file"),
            "truncated": verification.get("truncated", False),
            "head_verified": verification.get("head_verified", False),
            "error": verification.get("reason"),
            "warning": verification.get("warning"),
        }

    def _prune(self) -> None:
        """Remove audit logs older than retention period."""
        if not self._audit_dir.exists():
            return
        cutoff = time.time() - self._retention_days * 86400
        for f in self._audit_dir.glob("audit-*.jsonl"):
            try:
                if f.stat().st_mtime < cutoff:
                    f.unlink()
                    _state_path(f).unlink(missing_ok=True)
            except OSError:
                log.warning("Could not prune old audit log %s", f)
