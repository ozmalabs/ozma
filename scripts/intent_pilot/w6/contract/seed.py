"""Synthetic two-tenant W6 contract seed data.

The unmodified W6 page hard-codes the wire tenant label ``demo`` in its
history/events validators. Tenant isolation in this contract extension is
therefore scoped by loopback origin and browser profile, while the synthetic
wire envelope keeps ``tenant: "demo"``. Oracle comparisons carry the
profile-scoped tenant ID (``north`` or ``south``) as the tenant component.
"""

from __future__ import annotations

import copy

WIRE_TENANT = "demo"
TENANT_NAMES = ("north", "south")
PROFILES = {
    "north": "ozma-w6-contract-north",
    "south": "ozma-w6-contract-south",
}

# Deliberately planted in synthetic message text only. Generated artifacts
# (recorder traces, result JSON) must never contain these strings.
CONTENT_MARKERS = (
    "SYNTHETIC_CONTENT_MARKER_ALPHA",
    "SYNTHETIC_CONTENT_MARKER_BETA",
    "SYNTHETIC_CONTENT_MARKER_V2_ALPHA",
    "SYNTHETIC_CONTENT_MARKER_V2_BETA",
)
SECRET_MARKERS = ("SYNTHETIC_SECRET_TOKEN_NEVER_RECORD",)


def _row(row_id: int, revision: int, author: str, text: str) -> dict:
    return {"id": row_id, "revision": revision, "author": author, "text": text}


def _tenant(version: str, name: str) -> dict:
    if version == "v1":
        north = name == "north"
        base_seq = 0
        latest_ids = (3, 4)
        older_ids = (1, 2)
        author = "Ada"
        author_older_2 = "Ada"
        prefix = name
        if north:
            latest = [
                _row(3, 1, author, "north-a-3"),
                _row(4, 1, author, "north-a-4 SYNTHETIC_CONTENT_MARKER_ALPHA"),
            ]
            older = [
                _row(1, 1, author, "shared-label"),
                _row(2, 1, author_older_2, "north-a-2"),
            ]
        else:
            latest = [
                _row(3, 1, author, "south-a-3 SYNTHETIC_CONTENT_MARKER_BETA"),
                _row(4, 1, author, "south-a-4"),
            ]
            older = [
                _row(1, 1, author, "shared-label"),
                _row(2, 1, author_older_2, "south-a-2"),
            ]
        events = [
            {
                "seq": base_seq + 1,
                "kind": "edit",
                "row": _row(3, 2, author, f"{prefix}-a-3-edited"),
            },
            {"seq": base_seq + 2, "kind": "delete", "id": latest_ids[1]},
            {
                "seq": base_seq + 3,
                "kind": "add",
                "row": _row(5, 1, author, f"{prefix}-a-5"),
            },
        ]
        b_events = []
    elif version == "v2":
        north = name == "north"
        base_seq = 7
        latest_ids = (13, 14)
        older_ids = (11, 12)
        author = "Grace"
        author_older_2 = "Lin"
        prefix = name
        if north:
            latest = [
                _row(13, 1, author, "north-v2-a-13"),
                _row(14, 1, author, "north-v2-a-14 SYNTHETIC_CONTENT_MARKER_V2_ALPHA"),
            ]
            older = [
                _row(11, 1, author, "shared-v2-label"),
                _row(12, 1, author_older_2, "north-v2-a-12"),
            ]
        else:
            latest = [
                _row(13, 1, author, "south-v2-a-13"),
                _row(14, 1, author, "south-v2-a-14 SYNTHETIC_CONTENT_MARKER_V2_BETA"),
            ]
            older = [
                _row(11, 1, author, "shared-v2-label"),
                _row(12, 1, author_older_2, "south-v2-a-12"),
            ]
        events = [
            {
                "seq": base_seq + 1,
                "kind": "edit",
                "row": _row(13, 2, author, f"{prefix}-v2-a-13-edited"),
            },
            {"seq": base_seq + 2, "kind": "delete", "id": latest_ids[1]},
            {
                "seq": base_seq + 3,
                "kind": "add",
                "row": _row(15, 1, author, f"{prefix}-v2-a-15"),
            },
        ]
        b_events = []
    else:
        raise ValueError(f"unknown seed version: {version}")

    is_member_b = name == "north"
    if name == "north":
        read_markers = [{"channel": "a", "reader": "Ada", "last_read_id": 2}]
        presence = [{"channel": "a", "user": "Ada", "status": "online"}]
        mutation_log = [
            {"op": "seed", "channel": "a", "id": latest_ids[0], "revision": 2},
            {"op": "seed", "channel": "a", "id": latest_ids[1], "revision": 0},
            {"op": "seed", "channel": "a", "id": 5 if version == "v1" else 15, "revision": 1},
        ]
    else:
        read_markers = [{"channel": "a", "reader": "Lin", "last_read_id": 1}]
        presence = [{"channel": "a", "user": "Lin", "status": "away"}]
        mutation_log = [
            {"op": "seed", "channel": "a", "id": latest_ids[0], "revision": 2},
            {"op": "seed", "channel": "a", "id": latest_ids[1], "revision": 0},
        ]

    channels = {
        "a": {
            "seq": base_seq,
            "pages": {
                "": {"rows": latest, "next": "older"},
                "older": {
                    "rows": older,
                    "next": None,
                },
            },
            "events": events,
        },
    }
    if is_member_b:
        channels["b"] = {
            "seq": 0,
            "pages": {"": {"rows": [], "next": None}},
            "events": b_events,
        }

    return {
        "tenant": name,
        "profile": PROFILES[name],
        "wire_tenant": WIRE_TENANT,
        "version": version,
        "membership": {"a": True, "b": is_member_b},
        "channels": channels,
        "read_markers": copy.deepcopy(read_markers),
        "presence": copy.deepcopy(presence),
        "mutation_log": copy.deepcopy(mutation_log),
    }


def seed(version: str = "v1") -> dict:
    if version not in ("v1", "v2"):
        raise ValueError(f"unknown seed version: {version}")
    return {
        "version": version,
        "wire_tenant": WIRE_TENANT,
        "tenants": {name: _tenant(version, name) for name in TENANT_NAMES},
    }
