# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Single-owner, loopback Display fixture. Run with python -m controller.appliance_timer."""

import argparse
import asyncio
import json
import math
import sqlite3
import time
from pathlib import Path

from aiohttp import WSMsgType, web

# display_protocol installs the checked-in bindings on the Python import path.
from . import display_protocol as display  # isort: split

# isort: split
from ozma.v1 import display_pb2 as methods

ACTIONS = {1: "start", 2: "extend", 3: "cancel"}
METHODS = {
    source: methods.DisplayMethod(
        id="browser-definition",
        accepts=["application/json"],
        schemas=["room-timer"],
        location=methods.METHOD_LOCATION_DEVICE,
        interactions=interactions,
    )
    for source, interactions in {
        "touch": [methods.INTERACTION_TOUCH],
        "remote": [methods.INTERACTION_FOCUS, methods.INTERACTION_BUTTONS],
        "display": [],
    }.items()
}
LABELS = {"start": "Start 1 minute", "extend": "Add 1 minute", "cancel": "Cancel timer"}
DEFINITION = display.build_definition(
    {
        "name": "Room timer",
        "type": "column",
        "fields": {
            "status": "string",
            "remaining": "string",
            "revision": "uint",
            "input": "bool",
        },
        "actions": {key: {"id": i, "label": LABELS[key]} for i, key in ACTIONS.items()},
        "children": [
            {"type": "text", "metric": "remaining", "label": "Time remaining"},
            {"type": "text", "metric": "status", "label": "Status"},
            {
                "type": "row",
                "children": [
                    {"type": "text", "action": key, "text": LABELS[key]}
                    for key in ACTIONS.values()
                ],
            },
        ],
    },
    "room-timer",
    1,
)


class TimerOwner:
    """One writer. Every committed effect is also a complete recovery point."""

    def __init__(self, path, clock=time.time):
        self.clock = clock
        self.db = sqlite3.connect(path)
        self.db.execute(
            "CREATE TABLE IF NOT EXISTS definitions (version INTEGER PRIMARY KEY)"
        )
        version = (
            self.db.execute("SELECT MAX(version) FROM definitions").fetchone()[0] or 1
        )
        self.definition = self.build(version)
        self.db.execute(
            "CREATE TABLE IF NOT EXISTS grants (source TEXT PRIMARY KEY, until REAL)"
        )
        self.db.execute("""CREATE TABLE IF NOT EXISTS journal (
            revision INTEGER PRIMARY KEY, source TEXT, request TEXT, action TEXT,
            status TEXT, deadline REAL, UNIQUE(source, request))""")

    @staticmethod
    def build(version):
        return display.build_definition(
            json.loads(DEFINITION.definition_json)["layout"], DEFINITION.id, version
        )

    def refresh_definition(self):
        """Exercise a version-only definition change without changing the action table."""
        new = self.build(self.definition.version + 1)
        with self.db:
            self.db.execute("INSERT INTO definitions VALUES (?)", (new.version,))
        self.definition = new

    def state(self):
        row = self.db.execute(
            "SELECT revision,status,deadline FROM journal "
            "ORDER BY revision DESC LIMIT 1"
        ).fetchone()
        revision, status, deadline = row or (0, "Ready", 0)
        if status == "Running" and self.clock() >= deadline:
            with self.db:
                self.db.execute(
                    "INSERT INTO journal VALUES (?, 'owner', NULL, 'expire', 'Expired', 0)",
                    (revision + 1,),
                )
            return revision + 1, "Expired", 0
        return revision, status, deadline

    def apply(self, source, request, action, version, revision):
        """Call only with an admitted source. Revision pins the observed occurrence."""
        current, status, deadline = self.state()
        if (
            not request
            or action not in ACTIONS.values()
            or type(version) is not int
            or version != self.definition.version
        ):
            return "invalid"
        if type(revision) is not int:
            return "invalid"
        prior = self.db.execute(
            "SELECT action,revision FROM journal WHERE source=? AND request=?",
            (source, str(request)),
        ).fetchone()
        if prior:
            return "duplicate" if prior == (action, revision + 1) else "conflict"
        if revision != current:
            return "stale"
        if (action == "start") == (status == "Running"):
            return "inactive" if action != "start" else "busy"
        if action == "start":
            status, deadline = "Running", self.clock() + 60
        elif action == "extend":
            deadline += 60
        else:
            status, deadline = "Cancelled", 0
        with self.db:
            self.db.execute(
                "INSERT INTO journal VALUES (?,?,?,?,?,?)",
                (current + 1, source, str(request), action, status, deadline),
            )
        return "applied"

    def voice_binding(self, allow_extension):
        """Bind voice to this owner's observed timer revision, never a replacement."""
        revision, status, _ = self.state()
        version = self.definition.version
        target = f"timer:{revision}" if status == "Running" else None

        def lookup(occurrence):
            row = self.db.execute(
                "SELECT revision FROM journal WHERE source='voice' AND request=? AND action='extend'",
                (occurrence,),
            ).fetchone()
            if not row:
                return "absent"
            return "applied" if row[0] == revision + 1 else "denied"

        def extend(occurrence, timer, responder):
            if not target or timer != target or not allow_extension(responder, timer):
                return "denied"
            result = self.apply("voice", occurrence, "extend", version, revision)
            return "applied" if result in ("applied", "duplicate") else "denied"

        return target, extend, lookup

    def invoke(self, source, frame, admitted):
        if not admitted or source not in ("touch", "remote"):
            return "denied"
        tag, invoke = display.decode_frame(frame)
        if source == "remote":
            if (
                tag != display.TAG_INTERACTION_EVENT
                or invoke.WhichOneof("event") != "action"
            ):
                return "invalid"
            if (
                invoke.target_id != DEFINITION.id
                or invoke.node_id != invoke.action.action_id
            ):
                return "invalid"
            invoke = invoke.action
        elif tag != display.TAG_ACTION_INVOKE:
            return "invalid"
        params = display.action_invoke_params(invoke)
        if not isinstance(params, dict) or set(params) != {"version", "revision"}:
            return "invalid"
        return self.apply(
            source, invoke.idempotency_key, ACTIONS.get(invoke.action_id), **params
        )

    def update(self, sequence, admitted):
        revision, status, deadline = self.state()
        minutes, seconds = divmod(max(0, math.ceil(deadline - self.clock())), 60)
        return display.encode_frame(
            "data_update",
            display.build_data_update(
                self.definition,
                {
                    "revision": revision,
                    "status": status,
                    "remaining": f"{minutes:02}:{seconds:02}",
                    "input": admitted,
                },
                sequence=sequence,
            ),
        )


def create_app(
    owner,
    *,
    lease_seconds=300,
    allow_input=lambda source: source in ("remote", "touch"),
):
    app = web.Application()
    sockets = set()
    grants = dict(owner.db.execute("SELECT source,until FROM grants"))
    root = Path(__file__).resolve().parents[1] / "web" / "display"
    assets = {
        "": "appliances/index.html",
        "timer.js": "appliances/timer.js",
        "client.js": "client.js",
        "protocol.js": "protocol.js",
    }

    async def asset(request):
        name = request.match_info["name"]
        if name not in assets:
            raise web.HTTPNotFound()
        return web.FileResponse(root / assets[name])

    async def channel(request):
        if (
            request.headers.get("Origin") != f"http://{request.host}"
            or request.url.host != "127.0.0.1"
        ):
            raise web.HTTPForbidden()
        ws = web.WebSocketResponse(max_msg_size=4096, heartbeat=10)
        await ws.prepare(request)
        sockets.add(ws)
        try:
            hello = await ws.receive_json(timeout=5)
            source = hello.get("device_id") if isinstance(hello, dict) else None
            method = METHODS.get(source)
            if (
                not method
                or hello.get("method") != method.id
                or hello.get("type") != "register"
                or hello.get("protocol") != "protobuf"
            ):
                return ws

            def admitted():
                return (
                    source != "display"
                    and grants.get(source, 0) > owner.clock()
                    and allow_input(source)
                )

            def renew():
                if source != "display" and allow_input(source):
                    grants[source] = owner.clock() + lease_seconds
                    with owner.db:
                        owner.db.execute(
                            "INSERT OR REPLACE INTO grants VALUES (?,?)",
                            (source, grants[source]),
                        )

            if source not in grants:
                renew()
            await ws.send_json({"type": "registered"})
            version = owner.definition.version
            await ws.send_bytes(display.encode_frame("definition", owner.definition))
            sequence = 0
            while not ws.closed:
                if version != owner.definition.version:
                    new = owner.definition
                    patch = display.data_pb2.DefinitionPatch(
                        definition_id=new.id,
                        base_version=version,
                        version=new.version,
                        patch_json=json.dumps(
                            [
                                {
                                    "op": "replace",
                                    "path": "/version",
                                    "value": new.version,
                                }
                            ]
                        ).encode(),
                        hash=new.hash,
                    )
                    version = new.version
                    await ws.send_bytes(display.encode_frame("definition_patch", patch))
                sequence += 1
                await ws.send_bytes(owner.update(sequence, admitted()))
                try:
                    msg = await ws.receive(timeout=0.25)
                except TimeoutError:
                    continue
                if msg.type == WSMsgType.TEXT and msg.data == "renew":
                    renew()
                elif msg.type == WSMsgType.BINARY:
                    result = owner.invoke(source, msg.data, admitted())
                    await ws.send_json({"type": "receipt", "result": result})
                else:
                    break
        except (TimeoutError, ConnectionError, ValueError, TypeError):
            await ws.close(code=1002)
        finally:
            sockets.discard(ws)
        return ws

    async def shutdown(app):
        for ws in list(sockets):
            await ws.close(code=1001)

    async def lifecycle(app):
        async def expire():
            while True:
                owner.state()
                await asyncio.sleep(0.25)

        task = asyncio.create_task(expire())
        yield
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        owner.db.close()

    app.cleanup_ctx.append(lifecycle)
    app.on_shutdown.append(shutdown)
    app.router.add_get("/ws", channel)
    app.router.add_get("/{name:.*}", asset)
    return app


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--db", required=True)
    parser.add_argument("--port", type=int, default=8765)
    args = parser.parse_args()
    web.run_app(create_app(TimerOwner(args.db)), host="127.0.0.1", port=args.port)
