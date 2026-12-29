# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Local operator CLI: publish a trusted {definition, values} example to remote.

publish and update read JSON from stdin by default. update takes a partial
field-key/value object; it never extends the original lifetime.
"""

import argparse
import json
import sys

from . import display_protocol as display
from .appliance_timer_access import TimerAccess

MIME = "application/vnd.ozma.display-definition+json"
LIMIT = 256 * 1024


def native_offer(hello):
    offer = hello.get("display")
    methods = offer.get("methods") if isinstance(offer, dict) else None
    return isinstance(methods, list) and any(
        isinstance(m, dict)
        and m.get("id") == "native-widgets"
        and m.get("location") == "device"
        and isinstance(m.get("accepts"), list)
        and MIME in m["accepts"]
        and isinstance(m.get("interactions"), list)
        and all(i in m["interactions"] for i in ("buttons", "focus"))
        for m in methods
    )


def compile_example(example):
    """Keep authored IDs and document order; never infer tables from widgets."""
    doc = example["definition"]
    values = example["values"]
    if (
        not isinstance(doc["id"], str)
        or not doc["id"].strip()
        or doc["id"] == "room-timer"
        or type(doc["version"]) is not int
        or doc["version"] < 1
        or not isinstance(doc["layout"], dict)
        or not isinstance(values, dict)
    ):
        raise ValueError("Invalid definition or values")
    definition = display.data_pb2.DisplayDefinition(
        id=doc["id"],
        version=doc["version"],
        hash=display.definition_hash(doc),
        definition_json=display.canonical_json_bytes(doc),
    )
    for table in ("fields", "actions"):
        ids, keys = set(), set()
        if not isinstance(doc[table], list):
            raise TypeError("Expected a definition table")
        for entry in doc[table]:
            number, key = entry["id"], entry["key"]
            if (
                type(number) is not int
                or number <= 0
                or number in ids
                or not isinstance(key, str)
                or not key.strip()
                or key in keys
            ):
                raise ValueError("Invalid or duplicate table entry")
            ids.add(number)
            keys.add(key)
            if table == "fields":
                kind = entry["type"]
                if kind not in ("uint", "sint", "real", "string", "bool"):
                    raise ValueError("Unsupported field type")
                definition.fields.add(
                    id=number,
                    key=key,
                    type=display.value_type_for_name(kind),
                    unit=entry.get("unit"),
                    scale=entry.get("scale"),
                )
                if key in values:
                    value = values[key]
                    if type(value) not in {
                        "uint": (int,),
                        "sint": (int,),
                        "real": (float, int),
                        "string": (str,),
                        "bool": (bool,),
                    }[kind] or (kind == "uint" and value < 0):
                        raise ValueError("Field type mismatch")
            else:
                schema = entry.get("params_schema")
                if schema is None:
                    schema = ""
                definition.actions.add(
                    id=number,
                    key=key,
                    permissions=entry.get("permissions", []),
                    requires_confirmation=entry.get("requires_confirmation", False),
                    params_schema_json=(
                        schema.encode()
                        if isinstance(schema, str)
                        else display.canonical_json_bytes(schema)
                    ),
                )
    if values.keys() - {field.key for field in definition.fields}:
        raise ValueError("Unknown field")
    display.canonical_json_bytes(values)
    update = display.build_data_update(definition, values, sequence=1)
    frame = display.encode_frame("definition", definition)
    display.encode_frame("data_update", update)
    return frame, update


class Publications:
    def __init__(self, access):
        self.access = access
        self.db = access.db
        # Retain the generation on clear/expiry to invalidate old timer inputs,
        # including when publish and clear both happen between socket polls.
        self.db.execute("""CREATE TABLE IF NOT EXISTS native_display (
            digest BLOB PRIMARY KEY, generation INTEGER NOT NULL, until REAL NOT NULL,
            example TEXT, definition BLOB, data BLOB, last_version INTEGER NOT NULL)""")
        self.db.execute("""CREATE TRIGGER IF NOT EXISTS forget_native_display
            AFTER DELETE ON timer_access BEGIN
            DELETE FROM native_display WHERE digest=OLD.digest; END""")

    def expire(self):
        now = self.access.clock()
        if self.db.execute(
            "SELECT 1 FROM native_display WHERE until<=? AND data IS NOT NULL", (now,)
        ).fetchone():
            with self.db:
                self.db.execute(
                    "UPDATE native_display SET example=NULL, definition=NULL, data=NULL "
                    "WHERE until<=?",
                    (now,),
                )

    def current(self, digest):
        row = self.db.execute(
            "SELECT generation,native_display.until,definition,data FROM timer_access "
            "LEFT JOIN native_display USING(digest) WHERE digest=? AND role='remote' "
            "AND timer_access.until>?",
            (digest, self.access.clock()),
        ).fetchone()
        if not row:
            return None, None, None
        if row[0] is None:
            return 0, None, None
        generation, until, definition, data = row
        if until <= self.access.clock():
            return generation, None, None
        return generation, definition, data

    def change(self, operation, payload=None, seconds=120, *, expected=None):
        """An owner refresh replaces one exact publication without extending its lease."""
        with self.db:
            self.db.execute("BEGIN IMMEDIATE")
            now = self.access.clock()
            grant = self.db.execute(
                "SELECT digest,until FROM timer_access WHERE role='remote' AND until>?",
                (now,),
            ).fetchone()
            if not grant:
                raise ValueError("No active remote grant")
            digest, deadline = grant
            generation, until, previous, last_version = self.db.execute(
                "SELECT generation,until,example,last_version FROM native_display WHERE digest=?",
                (digest,),
            ).fetchone() or (0, 0, None, 0)
            if operation == "clear":
                self.db.execute(
                    "UPDATE native_display SET until=0, example=NULL, "
                    "definition=NULL, data=NULL WHERE digest=?",
                    (digest,),
                )
                return
            if operation == 'refresh':
                if (expected is None or not previous or until <= now
                        or expected != (digest, *self.current(digest))):
                    raise ValueError('Publication changed before refresh')
                deadline = min(deadline, until)
            if operation == 'refresh' or (operation == "publish" and 1 <= seconds <= 3600):
                generation += 1
                until = deadline if operation == 'refresh' else min(deadline, now + seconds)
                # The native session rejects duplicate/regressing full definitions.
                # Keep the wire version monotone even across a fast clear/republish.
                doc = payload["definition"]
                if type(doc["version"]) is not int or doc["version"] < 1:
                    raise ValueError("Invalid definition version")
                example = {
                    "definition": dict(
                        doc, version=max(doc["version"], last_version + 1)
                    ),
                    "values": payload["values"],
                }
            elif (
                operation == "update"
                and previous
                and until > now
                and isinstance(payload, dict)
            ):
                example = json.loads(previous)
                example["values"].update(payload)
            else:
                raise ValueError(
                    "Expected 1–3600 seconds or an active publication for update"
                )
            encoded = json.dumps(example, allow_nan=False)
            if len(encoded) > LIMIT:
                raise ValueError("Example too large")
            frame, update = compile_example(example)
            self.db.execute(
                "INSERT OR REPLACE INTO native_display VALUES (?,?,?,?,?,?,?)",
                (
                    digest,
                    generation,
                    until,
                    encoded,
                    frame,
                    update.SerializeToString(),
                    update.definition_version,
                ),
            )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--grants", required=True)
    commands = parser.add_subparsers(dest="operation", required=True)
    publish = commands.add_parser("publish")
    publish.add_argument("--seconds", type=int, default=120)
    for command in (publish, commands.add_parser("update")):
        command.add_argument(
            "file", nargs="?", type=argparse.FileType("rb"), default=sys.stdin.buffer
        )
    commands.add_parser("clear")
    args = parser.parse_args()
    access = TimerAccess(args.grants)
    try:
        payload = None
        if args.operation != "clear":
            raw = args.file.read(LIMIT + 1)
            if len(raw) > LIMIT:
                parser.error("Input too large")
            payload = json.loads(raw)
        Publications(access).change(
            args.operation, payload, getattr(args, "seconds", 120)
        )
    except (KeyError, TypeError, OverflowError, RecursionError, ValueError) as exc:
        parser.error(
            str(exc) if type(exc) is ValueError else "Invalid display document"
        )
    finally:
        access.db.close()


if __name__ == "__main__":
    main()
