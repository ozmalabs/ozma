"""Opt-in N4 execution model for deterministic fake targets only.

This module deliberately has no provider/device integration. It models the
review/approval boundary and ambiguous outcomes for tests and tooling only.
"""
from __future__ import annotations

import hashlib
import json
import os
import tempfile
import threading
from dataclasses import dataclass
from typing import Any


class N4Error(RuntimeError):
    pass


class StalePlan(N4Error):
    pass


class ApprovalRequired(N4Error):
    pass


class ManagementPathDependency(N4Error):
    pass


@dataclass(frozen=True)
class Plan:
    plan_id: str
    resource: str
    expected_revision: int
    before: Any
    desired: Any
    changes: tuple[Any, ...]


class FakeTarget:
    """In-memory target; intentionally cannot address real providers/devices."""

    def __init__(self, resource: str, state: Any, *, management_path: str | None = None):
        self.resource = resource
        self.state = state
        self.revision = 0
        self.management_path = management_path
        self.fail_after: int | None = None
        self.lose_ack = False
        self._lock = threading.Lock()

    def observe(self) -> tuple[int, Any]:
        with self._lock:
            return self.revision, self.state


class FakeExecutor:
    """Fake-only executor; all operations require explicit opt-in + approval."""

    def __init__(self, *, enabled: bool = False, journal_path: str | None = None):
        self.enabled = enabled
        self.journal_path = journal_path
        self._locks: dict[str, threading.Lock] = {}
        self._completed: set[str] = set()
        self._journal = self._load_journal()

    def _load_journal(self) -> dict[str, str]:
        if self.journal_path is None:
            return {}
        try:
            with open(self.journal_path, encoding="utf-8") as journal_file:
                journal = json.load(journal_file)
        except FileNotFoundError:
            return {}
        if not isinstance(journal, dict) or not all(
            isinstance(key, str) and isinstance(value, str)
            for key, value in journal.items()
        ):
            raise N4Error("fake journal must contain string plan IDs and statuses")
        self._completed = {key for key, value in journal.items() if value == "completed"}
        return journal

    def _save_journal(self) -> None:
        if self.journal_path is None:
            return
        directory = os.path.dirname(os.path.abspath(self.journal_path))
        fd, temporary_path = tempfile.mkstemp(prefix=".n4-journal-", dir=directory, text=True)
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as journal_file:
                json.dump(self._journal, journal_file, sort_keys=True)
                journal_file.flush()
                os.fsync(journal_file.fileno())
            os.replace(temporary_path, self.journal_path)
        finally:
            if os.path.exists(temporary_path):
                os.unlink(temporary_path)

    def plan(self, target: FakeTarget, desired: Any, *, changes: tuple[Any, ...] = ()) -> Plan:
        revision, before = target.observe()
        encoded = json.dumps([target.resource, revision, before, desired, changes], sort_keys=True)
        digest = hashlib.sha256(encoded.encode()).hexdigest()
        return Plan(digest, target.resource, revision, before, desired,
                    changes or ((before, desired),))

    def apply(self, target: FakeTarget, plan: Plan, *, approved_plan_id: str) -> str:
        if not self.enabled:
            raise ApprovalRequired("fake executor is disabled; set enabled=True explicitly")
        if approved_plan_id != plan.plan_id:
            raise ApprovalRequired("approval must name this exact plan")
        if target.management_path == target.resource and plan.desired != plan.before:
            raise ManagementPathDependency("refusing change that removes its management path")
        lock = self._locks.setdefault(target.resource, threading.Lock())
        with lock, target._lock:
            if plan.plan_id in self._completed:
                return "already-completed"
            if target.revision != plan.expected_revision or target.state != plan.before:
                raise StalePlan("target changed since plan inspection")
            self._journal[plan.plan_id] = "in-progress"
            self._save_journal()
            if target.fail_after is not None:
                if target.fail_after:
                    target.state = plan.desired
                    target.revision += 1
                self._journal[plan.plan_id] = "partial"
                self._save_journal()
                raise N4Error("injected partial failure; reconcile before retry")
            target.state = plan.desired
            target.revision += 1
            if target.lose_ack:
                self._journal[plan.plan_id] = "unknown"
                self._save_journal()
                raise N4Error("injected lost acknowledgement; reconcile before retry")
            self._journal[plan.plan_id] = "completed"
            self._completed.add(plan.plan_id)
            self._save_journal()
            return "completed"

    def reconcile(self, target: FakeTarget, plan: Plan) -> str:
        revision, state = target.observe()
        if state == plan.desired and revision > plan.expected_revision:
            self._journal[plan.plan_id] = "completed"
            self._completed.add(plan.plan_id)
            self._save_journal()
            return "completed"
        if state == plan.before and revision == plan.expected_revision:
            self._journal[plan.plan_id] = "not-applied"
            self._save_journal()
            return "not-applied"
        self._journal[plan.plan_id] = "partial"
        self._save_journal()
        return "partial"

    def restart(self) -> None:
        """Drop volatile locks; journal persists as an inspectable fake record."""
        self._locks.clear()

    def status(self, plan: Plan) -> str:
        return self._journal.get(plan.plan_id, "not-started")
