# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Local SQLite incident slice for one trusted observer and one fixed owner.

Callers must bind principals at a trusted local boundary. This module exposes
no network endpoint and does not subscribe to generic controller events.
"""

from contextlib import closing, contextmanager
from dataclasses import dataclass
import json
from pathlib import Path
import sqlite3


@dataclass(frozen=True)
class Scope:
    owner: str
    observer: str
    subject: str  # Scoped subject incarnation, not a reusable host name.
    vantage: str
    path: str


class DirectOwnerIncidents:
    MAX_ATTEMPTS = 3

    def __init__(self, path: Path, scope: Scope):
        if not all(vars(scope).values()):
            raise ValueError("A complete incident scope is required")
        self._path = path
        self._scope = scope
        with closing(sqlite3.connect(path)) as db:
            db.execute("PRAGMA journal_mode=WAL")
            db.executescript("""
                CREATE TABLE IF NOT EXISTS incident_scope (
                    id INTEGER PRIMARY KEY CHECK (id = 1), binding TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS incidents (
                    id INTEGER PRIMARY KEY, trigger_sequence INTEGER NOT NULL UNIQUE,
                    recurrence_of INTEGER, status TEXT NOT NULL,
                    delivery TEXT NOT NULL DEFAULT 'pending', attempts INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE IF NOT EXISTS observations (
                    sequence INTEGER PRIMARY KEY, observed_at INTEGER NOT NULL,
                    result TEXT NOT NULL, incident_id INTEGER
                );
                CREATE TABLE IF NOT EXISTS transitions (
                    incident_id INTEGER NOT NULL, action TEXT NOT NULL,
                    request_id TEXT NOT NULL UNIQUE, actor TEXT NOT NULL, at INTEGER NOT NULL,
                    reason TEXT NOT NULL, PRIMARY KEY (incident_id, action)
                );
                CREATE TABLE IF NOT EXISTS delivery_attempts (
                    incident_id INTEGER NOT NULL, attempt INTEGER NOT NULL, outcome TEXT NOT NULL,
                    PRIMARY KEY (incident_id, attempt)
                );
                CREATE TABLE IF NOT EXISTS inbox (
                    incident_id INTEGER PRIMARY KEY, recipient TEXT NOT NULL
                );
            """)
        binding = json.dumps(vars(scope), sort_keys=True)
        with self._transaction() as db:
            db.execute("INSERT OR IGNORE INTO incident_scope VALUES (1, ?)", (binding,))
            if db.execute("SELECT binding FROM incident_scope WHERE id = 1").fetchone()[0] != binding:
                raise ValueError("Incident database belongs to a different scope")

    @contextmanager
    def _transaction(self):
        with closing(sqlite3.connect(self._path)) as db, db:
            db.row_factory = sqlite3.Row
            db.execute("BEGIN IMMEDIATE")
            yield db

    def _require_owner(self, principal):
        if principal != self._scope.owner:
            raise PermissionError("Incident access denied")

    def observe(self, principal: str, *, sequence: int, observed_at: int, result: str):
        """Accept an ordered, restart-stable occurrence from the configured observer."""
        if principal != self._scope.observer:
            raise PermissionError("Observation denied")
        if sequence <= 0 or result not in {"reachable", "unreachable", "observer-unavailable"}:
            raise ValueError("Invalid reachability observation")
        with self._transaction() as db:
            previous = db.execute("SELECT * FROM observations WHERE sequence = ?", (sequence,)).fetchone()
            if previous is not None:
                if (previous["observed_at"], previous["result"]) != (observed_at, result):
                    raise ValueError("Observation key reused with different evidence")
                return True
            latest_sequence = db.execute("SELECT MAX(sequence) FROM observations").fetchone()[0]
            if latest_sequence is not None and sequence < latest_sequence:
                return False
            latest = db.execute("SELECT * FROM incidents ORDER BY id DESC LIMIT 1").fetchone()
            incident_id = None
            if latest is not None and latest["status"] != "resolved":
                incident_id = latest["id"]
            elif result == "unreachable":
                recurrence = latest["id"] if latest is not None else None
                # A buffered pre-resolution failure cannot open a recurrence.
                resolved = db.execute(
                    "SELECT at FROM transitions WHERE incident_id = ? AND action = 'resolved'", (recurrence,)
                ).fetchone()
                if resolved is None or observed_at > resolved["at"]:
                    incident_id = db.execute(
                        "INSERT INTO incidents (trigger_sequence, recurrence_of, status) VALUES (?, ?, 'triggered')",
                        (sequence, recurrence),
                    ).lastrowid
            db.execute("INSERT INTO observations VALUES (?, ?, ?, ?)", (sequence, observed_at, result, incident_id))
            return True

    def transition(self, principal: str, incident_id: int, *, action: str, request_id: str, at: int, reason: str):
        self._require_owner(principal)
        if action not in {"acknowledged", "resolved"} or not request_id or not reason:
            raise ValueError("Invalid incident transition")
        with self._transaction() as db:
            previous = db.execute("SELECT * FROM transitions WHERE request_id = ?", (request_id,)).fetchone()
            if previous is not None:
                if (previous["incident_id"], previous["action"], previous["at"], previous["reason"]) != (
                    incident_id, action, at, reason
                ):
                    raise ValueError("Transition key reused with different evidence")
                return False
            incident = db.execute("SELECT status FROM incidents WHERE id = ?", (incident_id,)).fetchone()
            if incident is None or incident["status"] == "resolved" or incident["status"] == action:
                return False
            latest_at = db.execute("""
                SELECT MAX(at) FROM (
                    SELECT at FROM transitions WHERE incident_id = ?
                    UNION ALL SELECT observed_at FROM observations WHERE incident_id = ?
                )
            """, (incident_id, incident_id)).fetchone()[0]
            if at < latest_at:
                raise ValueError("Transition precedes recorded evidence")
            db.execute("INSERT INTO transitions VALUES (?, ?, ?, ?, ?, ?)", (incident_id, action, request_id, principal, at, reason))
            db.execute("""
                UPDATE incidents SET status = ?,
                    delivery = CASE WHEN delivery = 'pending' THEN 'cancelled' ELSE delivery END
                WHERE id = ?
            """, (action, incident_id))
            return True

    def dispatch_one(self):
        """Try one local inbox write; a reserved attempt is never blindly replayed."""
        with self._transaction() as db:
            job = db.execute("""
                SELECT id, attempts FROM incidents WHERE status = 'triggered' AND delivery = 'pending'
                ORDER BY id LIMIT 1
            """).fetchone()
            if job is None:
                return None
            incident_id, previous_attempts = job
            attempt = previous_attempts + 1
            db.execute("UPDATE incidents SET delivery = 'uncertain', attempts = ? WHERE id = ?", (attempt, incident_id))
            db.execute("INSERT INTO delivery_attempts VALUES (?, ?, 'uncertain')", (incident_id, attempt))
        # A crash or ambiguous write failure keeps the committed reservation.
        # Only a definitive no-write result from the local adapter allows retry.
        with self._transaction() as db:
            status = db.execute("SELECT status FROM incidents WHERE id = ?", (incident_id,)).fetchone()[0]
            if status != "triggered":
                outcome = delivery = "cancelled"
            elif self._write_local_notice(db, incident_id):
                outcome = delivery = "accepted-locally"
            else:
                outcome = "not-accepted"
                delivery = "pending" if attempt < self.MAX_ATTEMPTS else "exhausted"
            db.execute("UPDATE incidents SET delivery = ? WHERE id = ?", (delivery, incident_id))
            db.execute("UPDATE delivery_attempts SET outcome = ? WHERE incident_id = ? AND attempt = ?", (outcome, incident_id, attempt))
        return delivery

    def _write_local_notice(self, db, incident_id):
        """Write in the caller's transaction; False must mean no write occurred."""
        db.execute("INSERT INTO inbox VALUES (?, ?)", (incident_id, self._scope.owner))
        return True

    def inbox(self, principal: str):
        self._require_owner(principal)
        with self._transaction() as db:
            return [
                {"incident_id": row[0], "notice": "observer-reports-unreachable"}
                for row in db.execute("SELECT incident_id FROM inbox WHERE recipient = ? ORDER BY incident_id", (principal,))
            ]

    def inspect(self, principal: str, incident_id: int):
        self._require_owner(principal)
        with self._transaction() as db:
            row = db.execute("SELECT * FROM incidents WHERE id = ?", (incident_id,)).fetchone()
            if row is None:
                return None
            result = dict(row) | {"scope": vars(self._scope).copy()}
            for table, order in (("observations", "sequence"), ("transitions", "rowid"), ("delivery_attempts", "attempt")):
                result[table] = [dict(item) for item in db.execute(
                    f"SELECT * FROM {table} WHERE incident_id = ? ORDER BY {order}", (incident_id,)
                )]
            return result
