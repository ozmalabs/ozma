#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Audit log integrity tests — v2 chain, truncation, HMAC and permissions."""

import asyncio
import hashlib
import json
import os
import stat
import sys
import tempfile
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent.parent.parent.parent / "controller"))

import audit_log
from audit_log import (
    ALG_HMAC_SHA256,
    ALG_SHA256,
    AuditConfigError,
    AuditEntry,
    AuditIntegrityError,
    AuditLogger,
    GENESIS,
    HMAC_KEY_ENV,
    _canonical_json,
    _state_mac,
    _state_path,
)


def _run(coro):
    return asyncio.run(coro)


def _start(logger: AuditLogger) -> None:
    _run(logger.start())


def _stop(logger: AuditLogger) -> None:
    _run(logger.stop())


def _read_entries(path: Path) -> list[dict]:
    return [json.loads(line) for line in path.read_text().splitlines()]


def _write_entries(path: Path, entries: list[dict]) -> None:
    path.write_text("\n".join(_canonical_json(e) for e in entries) + "\n")
    os.chmod(path, 0o600)


def _write_state(path: Path, entries: list[dict], *, mode: str = "unkeyed",
                 key: bytes | None = None,
                 keyed_from: int | None = None) -> None:
    state = {
        "v": 1,
        "file": path.name,
        "genesis": GENESIS,
        "size": path.stat().st_size,
        "entries": len(entries),
        "head": entries[-1]["hash"] if entries else GENESIS,
        "mode": mode,
        "keyed_from": keyed_from,
        "key_id": audit_log._key_id(key) if key is not None else None,
    }
    if mode == "keyed" and key is not None:
        state["mac"] = _state_mac(state, key)
    _atomic_test_write(_state_path(path), state)


def _atomic_test_write(path: Path, state: dict) -> None:
    path.write_text(_canonical_json(state) + "\n")
    os.chmod(path, 0o600)


def _resign(entries: list[dict], key: bytes | None = None) -> list[dict]:
    """Recompute a complete v2 chain (used to simulate an attacker)."""
    out: list[dict] = []
    prev = GENESIS
    for source in entries:
        entry = AuditEntry(
            timestamp=source["ts"],
            event_type=source["type"],
            source=source["source"],
            severity=source.get("severity", "info"),
            data=source["data"],
            prev_hash=prev,
        )
        entry.compute_hash(key)
        persisted = entry.to_dict()
        out.append(persisted)
        prev = entry.entry_hash
    return out


def _legacy_entries(count: int = 3, restart_at: int | None = None) -> list[dict]:
    """Build v1 entries: 32-hex truncated hash, no persisted prev_hash."""
    entries: list[dict] = []
    prev = GENESIS
    for index in range(count):
        timestamp = 1_700_000_000.0 + index
        data = {"i": index}
        if restart_at == index:
            prev = GENESIS
        content = (
            f"{timestamp}:login:node:"
            f"{json.dumps(data, sort_keys=True)}:{prev}"
        )
        digest = hashlib.sha256(content.encode()).hexdigest()[:32]
        entries.append({
            "ts": timestamp, "type": "login", "source": "node",
            "severity": "warning", "data": data, "hash": digest,
        })
        prev = digest
    return entries


class AuditLogTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.root = Path(self._tmp.name)
        self.audit_dir = self.root / "audit"
        self._saved_key_env = os.environ.pop(HMAC_KEY_ENV, None)

    def tearDown(self) -> None:
        os.environ.pop(HMAC_KEY_ENV, None)
        if self._saved_key_env is not None:
            os.environ[HMAC_KEY_ENV] = self._saved_key_env

    def logger(self) -> AuditLogger:
        return AuditLogger(audit_dir=self.audit_dir, retention_days=90)

    def enable_key(self, *, mode: int = 0o600, size: int = 32,
                   name: str = "audit.key") -> Path:
        path = self.root / name
        path.write_bytes(b"k" * size)
        os.chmod(path, mode)
        os.environ[HMAC_KEY_ENV] = str(path)
        return path

    def log(self, logger: AuditLogger, count: int, *,
            event_type: str = "login", severity: str = "info") -> None:
        for index in range(count):
            logger.log_event(
                event_type, "node", {"i": index}, severity=severity
            )

    def keyed_logger(self, count: int = 3) -> tuple[bytes, AuditLogger, Path]:
        key_path = self.enable_key()
        key = key_path.read_bytes()
        logger = self.logger()
        _start(logger)
        self.log(logger, count)
        path = logger.current_path
        _stop(logger)
        return key, logger, path


class TestEntryCanonicalHash(AuditLogTestCase):
    def test_full_sha256_and_all_persisted_fields(self) -> None:
        entry = AuditEntry(
            timestamp=1.5, event_type="power", source="node1",
            severity="critical", data={"action": "reset"},
            prev_hash=GENESIS,
        )
        digest = entry.compute_hash()
        self.assertEqual(len(digest), 64)
        self.assertEqual(entry.algorithm, ALG_SHA256)
        persisted = entry.to_dict()
        for key in ("v", "alg", "ts", "type", "source", "severity",
                    "data", "prev_hash", "hash"):
            self.assertIn(key, persisted)
        self.assertEqual(persisted["v"], 2)
        self.assertEqual(persisted["severity"], "critical")
        self.assertEqual(persisted["prev_hash"], GENESIS)

    def test_severity_and_prev_hash_change_digest(self) -> None:
        base = dict(timestamp=1.5, event_type="login", source="node",
                    data={"a": 1}, prev_hash=GENESIS)
        info = AuditEntry(severity="info", **base).compute_hash()
        warning = AuditEntry(severity="warning", **base).compute_hash()
        self.assertNotEqual(info, warning)
        other_prev = AuditEntry(
            severity="info", **{**base, "prev_hash": info}
        ).compute_hash()
        self.assertNotEqual(info, other_prev)


class TestRestartContinuity(AuditLogTestCase):
    def test_restart_links_to_previous_head_and_keeps_genesis(self) -> None:
        first = self.logger()
        _start(first)
        self.log(first, 2)
        path = first.current_path
        self.assertIsNotNone(path)
        _stop(first)

        before = _read_entries(path)
        self.assertEqual(before[0]["prev_hash"], GENESIS)

        second = self.logger()
        _start(second)
        self.assertEqual(second._prev_hash, before[-1]["hash"])
        second.log_event("login", "node", {"i": 2})
        _stop(second)

        after = _read_entries(path)
        self.assertEqual(len(after), 3)
        self.assertEqual(after[1]["prev_hash"], after[0]["hash"])
        self.assertEqual(after[2]["prev_hash"], after[1]["hash"])
        for entry in after:
            self.assertEqual(len(entry["hash"]), 64)
            self.assertEqual(entry["v"], 2)

        result = second.verify_chain()
        self.assertTrue(result["ok"])
        self.assertEqual(result["entries"], 3)
        self.assertTrue(result["head_verified"])
        self.assertFalse(result["keyed"])
        self.assertIn("unkeyed", result["warning"])

    def test_crash_after_first_append_is_recovered(self) -> None:
        logger = self.logger()
        _start(logger)
        path = logger.current_path
        _stop(logger)
        state = json.loads(_state_path(path).read_text())
        self.assertEqual(state["entries"], 0)

        entry = AuditEntry(
            timestamp=time.time(), event_type="login", source="node",
            data={"i": 0}, prev_hash=GENESIS,
        )
        entry.compute_hash()
        with path.open("a") as handle:
            handle.write(entry.to_jsonl() + "\n")
            handle.flush()
            os.fsync(handle.fileno())

        result = logger.verify_chain(path)
        self.assertTrue(result["ok"])
        self.assertTrue(result["state_stale"])
        self.assertEqual(result["entries"], 1)

        restarted = self.logger()
        _start(restarted)
        restarted.log_event("login", "node", {"i": 1})
        _stop(restarted)
        self.assertEqual(
            json.loads(_state_path(path).read_text())["entries"], 2
        )

    def test_restart_refuses_tampered_chain(self) -> None:
        logger = self.logger()
        _start(logger)
        self.log(logger, 2, severity="warning")
        path = logger.current_path
        _stop(logger)

        entries = _read_entries(path)
        entries[1]["severity"] = "fatalxx"  # same length: no truncation signal
        _write_entries(path, entries)

        with self.assertRaises(AuditIntegrityError):
            _start(self.logger())

    def test_crash_between_append_and_head_state_is_recovered(self) -> None:
        logger = self.logger()
        _start(logger)
        self.log(logger, 2)
        path = logger.current_path
        _stop(logger)

        state = json.loads(_state_path(path).read_text())
        entry = AuditEntry(
            timestamp=time.time(), event_type="login", source="node",
            data={"i": 99}, prev_hash=state["head"],
        )
        entry.compute_hash()
        with path.open("a") as handle:
            handle.write(entry.to_jsonl() + "\n")
            handle.flush()
            os.fsync(handle.fileno())

        result = logger.verify_chain(path)
        self.assertTrue(result["ok"])
        self.assertTrue(result["state_stale"])
        self.assertFalse(result["head_verified"])
        self.assertEqual(result["entries"], 3)

        restarted = self.logger()
        _start(restarted)
        restarted.log_event("login", "node", {"i": 100})
        _stop(restarted)
        self.assertEqual(len(_read_entries(path)), 4)
        self.assertEqual(
            json.loads(_state_path(path).read_text())["entries"], 4
        )


class TestTamperAndTruncation(AuditLogTestCase):
    def _logged(self, count: int = 4) -> tuple[AuditLogger, Path]:
        logger = self.logger()
        _start(logger)
        self.log(logger, count, severity="warning")
        path = logger.current_path
        _stop(logger)
        return logger, path

    def test_severity_tamper_without_size_change_detected(self) -> None:
        logger, path = self._logged()
        entries = _read_entries(path)
        entries[2]["severity"] = "fatalxx"
        _write_entries(path, entries)

        result = logger.verify_chain()
        self.assertFalse(result["ok"])
        self.assertFalse(result["truncated"])
        self.assertEqual(result["broken_at"], 2)
        self.assertIn("hash mismatch", result["reason"])

    def test_first_entry_tamper_detected(self) -> None:
        # The old verifier started at index 1 and never checked entry 0.
        logger, path = self._logged()
        entries = _read_entries(path)
        entries[0]["data"] = {"i": 9}
        _write_entries(path, entries)

        result = logger.verify_chain()
        self.assertFalse(result["ok"])
        self.assertEqual(result["broken_at"], 0)

    def test_unexpected_extra_field_rejected(self) -> None:
        logger, path = self._logged()
        entries = _read_entries(path)
        entries[1]["injected"] = "unauthenticated"
        _write_entries(path, entries)

        result = logger.verify_chain()
        self.assertFalse(result["ok"])
        self.assertIn("unexpected fields", result["reason"])

    def test_prefix_truncation_detected(self) -> None:
        logger, path = self._logged()
        lines = path.read_text().splitlines()
        path.write_text("\n".join(lines[1:]) + "\n")

        result = logger.verify_chain()
        self.assertFalse(result["ok"])
        self.assertTrue(result["truncated"])
        self.assertIn("truncated", result["reason"])

    def test_tail_truncation_detected(self) -> None:
        logger, path = self._logged()
        lines = path.read_text().splitlines()
        path.write_text("\n".join(lines[:-1]) + "\n")

        result = logger.verify_chain()
        self.assertFalse(result["ok"])
        self.assertTrue(result["truncated"])

    def test_rechain_without_updating_head_state_detected(self) -> None:
        logger, path = self._logged()
        entries = _read_entries(path)
        entries[1]["data"] = {"i": 42}
        _write_entries(path, _resign(entries))

        result = logger.verify_chain()
        self.assertFalse(result["ok"])
        self.assertIn("re-chained", result["reason"])

    def test_chain_larger_than_old_10k_window_verified_from_genesis(self) -> None:
        path = self.audit_dir / f"audit-{time.strftime('%Y%m%d')}.jsonl"
        self.audit_dir.mkdir(mode=0o700, parents=True)
        entries: list[dict] = []
        prev = GENESIS
        for index in range(10_005):
            entry = AuditEntry(
                timestamp=1_700_000_000.0 + index, event_type="bulk",
                source="node", data={"i": index}, prev_hash=prev,
            )
            entry.compute_hash()
            persisted = entry.to_dict()
            entries.append(persisted)
            prev = entry.entry_hash
        _write_entries(path, entries)
        _write_state(path, entries)

        entries[3]["data"] = {"i": 9}  # outside the last-10k window
        _write_entries(path, entries)

        result = self.logger().verify_chain()
        self.assertFalse(result["ok"])
        self.assertEqual(result["broken_at"], 3)
        self.assertEqual(result["entries"], 10_005)


class TestPermissions(AuditLogTestCase):
    def test_directory_file_and_head_state_are_private(self) -> None:
        logger = self.logger()
        _start(logger)
        self.log(logger, 1)
        path = logger.current_path
        _stop(logger)

        self.assertEqual(stat.S_IMODE(self.audit_dir.stat().st_mode), 0o700)
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        self.assertEqual(
            stat.S_IMODE(_state_path(path).stat().st_mode), 0o600
        )

    def test_existing_loose_permissions_are_tightened(self) -> None:
        self.audit_dir.mkdir(mode=0o755, parents=True)
        os.chmod(self.audit_dir, 0o755)
        path = self.audit_dir / f"audit-{time.strftime('%Y%m%d')}.jsonl"
        path.write_text("")
        os.chmod(path, 0o664)

        logger = self.logger()
        _start(logger)
        self.log(logger, 1)
        _stop(logger)

        self.assertEqual(stat.S_IMODE(self.audit_dir.stat().st_mode), 0o700)
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)

    def test_key_file_with_group_access_rejected(self) -> None:
        self.enable_key(mode=0o644)
        with self.assertRaises(AuditConfigError):
            _start(self.logger())

    def test_short_key_file_rejected(self) -> None:
        self.enable_key(size=16)
        with self.assertRaises(AuditConfigError):
            _start(self.logger())

    def test_missing_key_file_fails_closed(self) -> None:
        os.environ[HMAC_KEY_ENV] = str(self.root / "does-not-exist")
        with self.assertRaises(AuditConfigError):
            _start(self.logger())


class TestKeyedChain(AuditLogTestCase):
    def test_keyed_entries_use_hmac_and_verify(self) -> None:
        key, logger, path = self.keyed_logger()
        entries = _read_entries(path)
        self.assertTrue(all(e["alg"] == ALG_HMAC_SHA256 for e in entries))
        self.assertTrue(all(len(e["hash"]) == 64 for e in entries))
        state = json.loads(_state_path(path).read_text())
        self.assertEqual(state["mode"], "keyed")
        self.assertEqual(state["keyed_from"], 0)
        self.assertIn("mac", state)

        result = logger.verify_chain()
        self.assertTrue(result["ok"])
        self.assertTrue(result["keyed"])
        self.assertTrue(result["head_verified"])
        self.assertIsNone(result["warning"])

    def test_keyed_restart_continues_chain(self) -> None:
        key, first, path = self.keyed_logger(2)
        second = self.logger()
        _start(second)
        second.log_event("login", "node", {"i": 2})
        _stop(second)
        entries = _read_entries(path)
        self.assertEqual(entries[2]["prev_hash"], entries[1]["hash"])
        self.assertEqual(entries[2]["alg"], ALG_HMAC_SHA256)
        result = second.verify_chain()
        self.assertTrue(result["ok"])
        self.assertTrue(result["keyed"])

    def test_keyed_chain_refuses_restart_without_key(self) -> None:
        self.keyed_logger()
        os.environ.pop(HMAC_KEY_ENV, None)
        with self.assertRaises(AuditIntegrityError):
            _start(self.logger())

        result = self.logger().verify_chain()
        self.assertFalse(result["ok"])
        self.assertTrue(result["keyed"])
        self.assertIn("keyed", result["reason"])

    def test_wrong_key_rejected(self) -> None:
        self.keyed_logger()
        other = self.root / "other.key"
        other.write_bytes(b"z" * 32)
        os.chmod(other, 0o600)
        os.environ[HMAC_KEY_ENV] = str(other)

        with self.assertRaises(AuditIntegrityError):
            _start(self.logger())
        result = self.logger().verify_chain()
        self.assertFalse(result["ok"])
        self.assertIn("authentication failed", result["reason"])

    def test_rechain_without_key_rejected(self) -> None:
        key, logger, path = self.keyed_logger()
        entries = _read_entries(path)
        entries[1]["data"] = {"i": 42}
        entries = _resign(entries, key=None)
        _write_entries(path, entries)
        # Attacker updates the visible head fields but cannot forge the MAC.
        state = json.loads(_state_path(path).read_text())
        state.update({
            "size": path.stat().st_size,
            "entries": len(entries),
            "head": entries[-1]["hash"],
        })
        _atomic_test_write(_state_path(path), state)

        result = logger.verify_chain()
        self.assertFalse(result["ok"])
        self.assertIn("authentication failed", result["reason"])
        with self.assertRaises(AuditIntegrityError):
            _start(self.logger())

    def test_keyed_state_deletion_is_not_accepted_as_unkeyed(self) -> None:
        _key, logger, path = self.keyed_logger()
        entries = _read_entries(path)
        entries[1]["data"] = {"i": 42}
        _write_entries(path, _resign(entries, key=None))
        _state_path(path).unlink()

        result = logger.verify_chain()
        self.assertFalse(result["ok"])
        self.assertIn("possible downgrade", result["reason"])

    def test_keyed_entry_downgrade_rejected(self) -> None:
        key, logger, path = self.keyed_logger()
        entries = _read_entries(path)
        last = entries[-1]
        last["alg"] = ALG_SHA256
        canonical = {k: last[k] for k in (
            "v", "alg", "ts", "type", "source", "severity", "data",
            "prev_hash",
        )}
        last["hash"] = hashlib.sha256(
            _canonical_json(canonical).encode()
        ).hexdigest()
        _write_entries(path, entries)
        # Even a state file that is validly re-signed with the key must not
        # allow an entry inside the keyed prefix to fall back to plain SHA-256.
        _write_state(path, entries, mode="keyed", key=key, keyed_from=0)

        result = logger.verify_chain()
        self.assertFalse(result["ok"])
        self.assertIn("downgraded", result["reason"])

    def test_key_upgrade_from_unkeyed_chain_is_recorded(self) -> None:
        unkeyed = self.logger()
        _start(unkeyed)
        self.log(unkeyed, 2)
        path = unkeyed.current_path
        _stop(unkeyed)

        self.enable_key()
        upgraded = self.logger()
        _start(upgraded)
        upgraded.log_event("login", "node", {"i": 2})
        _stop(upgraded)

        state = json.loads(_state_path(path).read_text())
        self.assertEqual(state["mode"], "keyed")
        self.assertEqual(state["keyed_from"], 2)
        entries = _read_entries(path)
        self.assertEqual(entries[2]["alg"], ALG_HMAC_SHA256)
        result = upgraded.verify_chain()
        self.assertTrue(result["ok"])
        self.assertTrue(result["keyed"])

    def test_unkeyed_rechain_is_explicitly_reported(self) -> None:
        logger = self.logger()
        _start(logger)
        self.log(logger, 3)
        path = logger.current_path
        _stop(logger)

        entries = _read_entries(path)
        entries[1]["data"] = {"i": 42}
        entries = _resign(entries, key=None)
        _write_entries(path, entries)
        _write_state(path, entries, mode="unkeyed")

        result = logger.verify_chain()
        # No key means no cryptographic authentication: a writer with access
        # to both the log and its head state can re-chain. The result must say
        # so rather than imply integrity.
        self.assertTrue(result["ok"])
        self.assertFalse(result["keyed"])
        self.assertIn("unkeyed", result["warning"])
        self.assertIn("can re-chain", result["warning"])


class TestLegacyFiles(AuditLogTestCase):
    def _legacy_file(self, restart_at: int | None = None) -> Path:
        self.audit_dir.mkdir(mode=0o700, parents=True)
        path = self.audit_dir / f"audit-{time.strftime('%Y%m%d')}.jsonl"
        entries = _legacy_entries(restart_at=restart_at)
        _write_entries(path, entries)
        return path

    def test_legacy_chain_verifies_and_is_reported_as_legacy(self) -> None:
        path = self._legacy_file()
        result = self.logger().verify_chain(path)
        self.assertTrue(result["ok"])
        self.assertTrue(result["legacy"])
        self.assertFalse(result["head_verified"])
        self.assertFalse(result["keyed"])
        self.assertTrue(any("no head state" in w for w in result["warnings"]))
        self.assertTrue(any("legacy v1" in w for w in result["warnings"]))

    def test_legacy_restart_boundary_is_distinguished(self) -> None:
        path = self._legacy_file(restart_at=2)
        result = self.logger().verify_chain(path)
        self.assertTrue(result["ok"])
        self.assertEqual(result["legacy_boundaries"], 1)

    def test_legacy_tamper_detected(self) -> None:
        path = self._legacy_file()
        entries = _read_entries(path)
        entries[1]["data"] = {"i": 9}
        _write_entries(path, entries)
        result = self.logger().verify_chain(path)
        self.assertFalse(result["ok"])
        self.assertEqual(result["broken_at"], 1)

    def test_logger_appends_v2_after_legacy_prefix(self) -> None:
        path = self._legacy_file()
        legacy_head = _read_entries(path)[-1]["hash"]
        logger = self.logger()
        _start(logger)
        logger.log_event("login", "node", {"i": 99})
        _stop(logger)

        entries = _read_entries(path)
        self.assertEqual(entries[3]["prev_hash"], legacy_head)
        self.assertEqual(entries[3]["v"], 2)
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        result = logger.verify_chain()
        self.assertTrue(result["ok"])
        self.assertTrue(result["legacy"])
        self.assertTrue(result["head_verified"])
        self.assertEqual(result["entries"], 4)

    def test_keyed_upgrade_from_legacy_prefix(self) -> None:
        path = self._legacy_file()
        key = self.enable_key().read_bytes()
        logger = self.logger()
        _start(logger)
        logger.log_event("login", "node", {"i": 99})
        _stop(logger)

        state = json.loads(_state_path(path).read_text())
        self.assertEqual(state["mode"], "keyed")
        self.assertEqual(state["keyed_from"], 3)
        self.assertEqual(_read_entries(path)[3]["alg"], ALG_HMAC_SHA256)
        result = logger.verify_chain()
        self.assertTrue(result["ok"])
        self.assertTrue(result["keyed"])
        self.assertTrue(result["legacy"])


class TestStateAnchoring(AuditLogTestCase):
    def test_missing_head_state_reported_without_claiming_truncation_proof(self) -> None:
        logger = self.logger()
        _start(logger)
        self.log(logger, 2)
        path = logger.current_path
        _stop(logger)
        _state_path(path).unlink()

        result = logger.verify_chain()
        self.assertTrue(result["ok"])
        self.assertFalse(result["head_verified"])
        self.assertTrue(any("no head state" in w for w in result["warnings"]))

    def test_head_state_for_another_file_rejected(self) -> None:
        _key, logger, path = self.keyed_logger()
        state = json.loads(_state_path(path).read_text())
        state["file"] = "audit-19990101.jsonl"
        state["mac"] = _state_mac(state, _key)
        _atomic_test_write(_state_path(path), state)

        result = logger.verify_chain()
        self.assertFalse(result["ok"])
        self.assertIn("different file", result["reason"])


if __name__ == "__main__":
    unittest.main()
