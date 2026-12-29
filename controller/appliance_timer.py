# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Single-owner Display timer. Loopback by default; LAN requires TLS and operator grants."""

import argparse
import asyncio
import json
import math
import sqlite3
import ssl
import time
from pathlib import Path

from aiohttp import WSMsgType, web

# display_protocol installs the checked-in bindings on the Python import path.
from . import display_protocol as display  # isort: split

from .appliance_publish import Publications, native_offer
from .appliance_timer_access import COOKIE, TimerAccess, guard, https_origin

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
            "definition.version": "uint",
        },
        "actions": {key: {"id": i, "label": LABELS[key]} for i, key in ACTIONS.items()},
        "children": [
            {"type": "text", "metric": "remaining", "label": "Time remaining"},
            {"type": "text", "metric": "status", "label": "Status"},
            {
                "type": "row",
                "children": [
                    {
                        "type": "text", "action": key, "text": LABELS[key],
                        "params": {"version": "{definition.version}", "revision": "{revision}"},
                        "enabled_when": {"input": True, "status":
                            ["Ready", "Cancelled", "Expired"] if key == "start" else ["Running"]},
                    }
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

    def invoke(self, source, frame, admitted, *, generation=0):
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
        if generation:
            if type(params["version"]) is not int:
                return "invalid"
            params["version"] -= generation
        return self.apply(
            source, invoke.idempotency_key, ACTIONS.get(invoke.action_id), **params
        )

    def update(self, sequence, admitted, definition=None):
        definition = definition or self.definition
        revision, status, deadline = self.state()
        minutes, seconds = divmod(max(0, math.ceil(deadline - self.clock())), 60)
        return display.encode_frame(
            "data_update",
            display.build_data_update(
                definition,
                {
                    "revision": revision,
                    "status": status,
                    "remaining": f"{minutes:02}:{seconds:02}",
                    "input": admitted,
                    "definition.version": definition.version,
                },
                sequence=sequence,
            ),
        )


def create_app(
    owner,
    *,
    access=None,
    origin=None,
    lease_seconds=300,
    preview_for=None,
    media_for=None,
    intent_for=None,
    allow_input=lambda source: source in ("remote", "touch"),
):
    """Optional preview_for(pairing_digest, generation, handle) returns a trusted
    (MediaPreviewAssets, viewer_scope, subject) binding or None. Register only
    handles published for this pairing. No viewer identity comes from the body.
    media_for(pairing_digest, generation) must return the same host-authorised
    MediaPublication for all connections or None. Neither the remote role nor
    an advertised renderer capability grants permission to control playback.
    """
    if intent_for is not None:
        if media_for is not None:
            raise ValueError('Supply a single intent registry')
        media_for = intent_for
    if preview_for is not None and (access is None or not callable(preview_for)):
        raise ValueError('Preview delivery requires paired HTTPS access and a host binding')
    if media_for is not None and (access is None or not callable(media_for)):
        raise ValueError('Media controls require paired HTTPS access and a host binding')
    app = web.Application(middlewares=[guard(access, origin)])
    sockets = set()
    publications = Publications(access) if access is not None else None
    grants = dict(owner.db.execute("SELECT source,until FROM grants"))
    root = Path(__file__).resolve().parents[1] / "web" / "display"
    assets = {
        "": "appliances/index.html",
        "timer.js": "appliances/timer.js",
        "diagnostics-link.js": "appliances/diagnostics-link.js",
        "client.js": "client.js",
        "interaction-motion.js": "interaction-motion.js",
        "interaction-appearance.js": "interaction-appearance.js",
        "interaction-composition.js": "interaction-composition.js",
        "activity-art.js": "activity-art.js",
        "tv-home/manipulation.js": "tv-home/manipulation.js",
        "tv-home/dial.css": "tv-home/dial.css",
        "tv-home/media-options.js": "tv-home/media-options.js",
        "tv-home/media-options.css": "tv-home/media-options.css",
        "protocol.js": "protocol.js",
    }

    if access is not None:
        assets["diagnostics"] = "appliances/diagnostics.html"
        assets["diagnostics.js"] = "appliances/diagnostics.js"

    async def asset(request):
        name = request.match_info["name"]
        if name == "logo.svg":
            return web.FileResponse(Path(__file__).parent / "static" / "logo.svg")
        if access is not None and name in ("", "pair.js"):
            row = access.lookup(request.cookies.get(COOKIE))
            if name == "pair.js" or not (row and row[0]):
                return web.FileResponse(root / "appliances" / (name or "pair.html"))
        if name not in assets:
            raise web.HTTPNotFound()
        return web.FileResponse(root / assets[name])

    async def preview(request):
        # Fixed-length POST keeps opaque handles out of URLs and access logs.
        if (request.content_length != 128 or request.content_type != 'text/plain'
                or 'Content-Encoding' in request.headers):
            raise web.HTTPBadRequest()
        raw = await request.read()
        if len(raw) != 128 or any(c not in b'0123456789abcdef' for c in raw):
            raise web.HTTPBadRequest()
        fingerprint, handle = raw[:64].decode(), raw[64:].decode()
        digest = access.digest(request.cookies[COOKIE])
        generation, frame, _ = publications.current(digest)
        if not frame:
            raise web.HTTPNotFound()
        _, definition = display.decode_frame(frame)
        if definition.hash.hex() != fingerprint:
            raise web.HTTPNotFound()
        composition = json.loads(definition.definition_json)
        for name in ('meta', 'ozma_ir', 'composition'):
            if not isinstance(composition, dict):
                raise web.HTTPNotFound()
            composition = composition.get(name)
        if not isinstance(composition, dict) or composition.get('artwork') is False:
            raise web.HTTPNotFound()
        def entries(name):
            table = composition.get(name)
            if isinstance(table, dict):
                yield from (v for v in table.values() if isinstance(v, dict))
        featured = any(v.get('asset') == handle for v in entries('media'))
        temporal = any(p.get('asset') == handle for v in entries('adjustments')
                       if isinstance(v.get('previews'), list) for p in v['previews'] if isinstance(p, dict))
        if not (featured or temporal):
            raise web.HTTPNotFound()
        binding = preview_for(digest, generation, handle)
        if not binding:
            raise web.HTTPNotFound()
        store, scope, subject = binding
        png = store.resolve(scope, subject, handle)
        if (not png or len(png) > 256 * 1024
                or publications.current(digest)[:2] != (generation, frame)):
            raise web.HTTPNotFound()
        return web.Response(body=png, content_type='image/png', headers={
            'Cross-Origin-Resource-Policy': 'same-origin', 'X-Content-Type-Options': 'nosniff'})

    async def channel(request):
        ws = web.WebSocketResponse(max_msg_size=4096, heartbeat=10)
        await ws.prepare(request)
        sockets.add(ws)
        try:
            hello = await ws.receive_json(timeout=5)
            source = hello.get("device_id") if isinstance(hello, dict) else None

            def authorized():
                if access is None:
                    return True
                row = access.lookup(request.cookies.get(COOKIE))
                return bool(row and row[0] and row[0] == source)

            if not authorized():
                await ws.close(code=1008)
                return ws
            lease_key = (
                source
                if access is None
                else access.digest(request.cookies[COOKIE]).hex()
            )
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
                    and grants.get(lease_key, 0) > owner.clock()
                    and allow_input(source)
                )

            def renew():
                if source != "display" and allow_input(source):
                    grants[lease_key] = owner.clock() + lease_seconds
                    with owner.db:
                        owner.db.execute(
                            "INSERT OR REPLACE INTO grants VALUES (?,?)",
                            (lease_key, grants[lease_key]),
                        )

            if lease_key not in grants:
                renew()
            await ws.send_json({"type": "registered"})
            if not authorized():
                await ws.close(code=1008)
                return ws
            native = (
                publications is not None and source == "remote" and (
                    native_offer(hello) or (preview_for is not None and hello.get('paired_previews') is True)
                )
            )
            digest = bytes.fromhex(lease_key) if native else None
            version = None
            selected = None
            sequence = 0
            while not ws.closed:
                if not authorized():
                    await ws.close(code=1008)
                    break
                generation, frame, data = (
                    publications.current(digest) if native else (0, None, None)
                )
                if generation is None:
                    await ws.close(code=1008)
                    break
                selection = (generation, frame is not None)
                if selection != selected:
                    selected = selection
                    sequence = 0
                    version = owner.definition.version
                    if frame is None:
                        # A native timer restored after a publication gets a fresh
                        # wire version without disturbing other clients' timers.
                        timer = (
                            owner.build(version + generation)
                            if generation else owner.definition
                        )
                        frame = display.encode_frame("definition", timer)
                    await ws.send_bytes(frame)
                    # Recheck grant, expiry and selection after every awaited write.
                    continue
                if data is None and version != owner.definition.version:
                    if native:
                        selected = None
                        continue
                    new = owner.definition
                    timer = new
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
                    if not authorized():
                        await ws.close(code=1008)
                        break
                sequence += 1
                if data is None:
                    await ws.send_bytes(owner.update(sequence, admitted(), timer))
                else:
                    update = display.data_pb2.DataUpdate.FromString(data)
                    update.sequence = sequence
                    await ws.send_bytes(display.encode_frame("data_update", update))
                try:
                    msg = await ws.receive(timeout=0.25)
                except TimeoutError:
                    continue
                if not authorized():
                    await ws.close(code=1008)
                    break
                writable = data is None
                if native:
                    current, active, _ = publications.current(digest)
                    writable = writable and current == generation and active is None
                if msg.type == WSMsgType.TEXT and msg.data == "renew":
                    if writable:
                        renew()
                elif msg.type == WSMsgType.BINARY:
                    result = "denied"
                    receipt = {'type':'receipt'}
                    if native and data is not None and hello.get('media_receipts') is True:
                        tag, event = display.decode_frame(msg.data)
                        if tag == display.TAG_INTERACTION_EVENT and event.WhichOneof('event') == 'action':
                            receipt['key'] = str(event.action.idempotency_key)
                    if writable:
                        result = owner.invoke(
                            source, msg.data, admitted(), generation=generation
                        )
                    elif (media_for is not None and native and native_offer(hello)
                          and hello.get('paired_previews') is not True
                          and data is not None and current == generation and active == frame and admitted()):
                        from .media_publication import IntentPublication, IntentRegistrations
                        binding = media_for(digest, generation)
                        if isinstance(binding, IntentPublication):
                            def valid():
                                return (not ws.closed and authorized() and admitted()
                                        and media_for(digest, generation) is binding
                                        and publications.current(digest) == (generation, frame, data))
                            result = await binding.dispatch(frame, msg.data, valid)
                            if isinstance(media_for, IntentRegistrations):
                                await ws.send_json(dict(receipt, result=result))
                                try:
                                    await media_for.refresh(publications, (digest, generation, frame, data),
                                                            binding, result, valid)
                                except Exception:
                                    # Presentation failure must never replay an effect or revise its receipt.
                                    await ws.close(code=1011, message=b'Media refresh unavailable')
                                continue
                    await ws.send_json(dict(receipt, result=result))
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
                if publications is not None:
                    publications.expire()
                await asyncio.sleep(0.25)

        task = asyncio.create_task(expire())
        yield
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        owner.db.close()
        if access is not None:
            access.db.close()

    async def protect(request, response):
        response.headers["Cache-Control"] = "no-store"
        response.headers["Referrer-Policy"] = "same-origin"
        response.headers["Content-Security-Policy"] = (
            "default-src 'self'; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'; "
            "base-uri 'none'; object-src 'none'; connect-src 'self' "
            + (origin.replace("https:", "wss:") if origin else "ws://127.0.0.1:*")
        )
        if preview_for is not None and request.path == '/':
            response.headers['Content-Security-Policy'] += "; img-src 'self' data:"
        if request.path == "/diagnostics":
            response.headers["Content-Security-Policy"] = (
                "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; "
                "frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
            )

    app.cleanup_ctx.append(lifecycle)
    app.on_response_prepare.append(protect)
    app.on_shutdown.append(shutdown)
    app.router.add_get("/ws", channel)
    if preview_for is not None:
        app.router.add_post('/display/preview', preview)
    app.router.add_get("/{name:.*}", asset)
    return app


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--db", required=True)
    parser.add_argument("--port", type=int, default=8765)
    parser.add_argument(
        "--lan-bind", help="Explicit LAN address; requires all TLS and grant options"
    )
    parser.add_argument("--origin", type=https_origin)
    parser.add_argument("--cert")
    parser.add_argument("--key")
    parser.add_argument("--grants")
    args = parser.parse_args()
    options = (args.lan_bind, args.origin, args.cert, args.key, args.grants)
    context = access = None
    if any(option is not None for option in options):
        if not all(options):
            parser.error(
                "Specify --lan-bind, --origin, --cert, --key and --grants together"
            )
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.minimum_version = ssl.TLSVersion.TLSv1_2
        context.load_cert_chain(args.cert, args.key)
        access = TimerAccess(args.grants)
    app = create_app(TimerOwner(args.db), access=access, origin=args.origin)
    web.run_app(
        app,
        host=args.lan_bind or "127.0.0.1",
        port=args.port,
        ssl_context=context,
        access_log=None,
    )


if __name__ == "__main__":
    main()
