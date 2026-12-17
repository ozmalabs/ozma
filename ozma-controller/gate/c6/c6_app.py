# SPDX-License-Identifier: AGPL-3.0-only
"""The C6 gate's legacy app (``--legacy-asgi-app c6_app:app``).

Runs the Python controller's unit tests *inside the legacy worker*, after
the launcher installed its core clients (``CoreRegistryShim``,
``CoreIdentityShim``, ``CoreAuditShim``) and its write guard
(``CoreStateGuard``) and connected to the Rust core. So every ``AppState``,
``NodeTokenStore``, ``UserManager``, ``auth`` and ``AuditLogger`` the tests
build is the core client main.py gets in the legacy capability, and every
write to core-owned state is refused and recorded.

    POST /__c6/run   {"name": ..., "args": [pytest args]}   -> 202 {"job": name}
    GET  /__c6/job?name=...                                 -> {"done", "exit", "violations"}
    GET  /health                                            -> {"ok": true}

Both ``/__c6`` routes need ``x-c6-secret: $OZMA_C6_SECRET``. pytest runs in
a thread (one job at a time); the shims run their core calls on the core
connection's loop (``_on_loop``). The plugin is :mod:`c6_plugin`.
"""
import asyncio
import hmac
import json
import os
import sys
import threading
from urllib.parse import parse_qs

SECRET = os.environ.get('OZMA_C6_SECRET', '')
JOBS = {}
_LOCK = threading.Lock()
LOOP = None


class CoreOwnedStateError(OSError):
    """Gate-only refusal for writes to files owned by the Rust core."""


class CoreStateGuard:
    """Record and refuse writes to core-owned state during the C6 gate."""

    def __init__(self):
        controller = os.getcwd()
        self.files = {
            os.path.normpath(os.path.join(controller, name))
            for name in ('users.json', 'users.tmp', 'users.json.lock',
                         'nodes_meta.json', 'node_tokens.json', 'mesh_registry.json')
        }
        self.dirs = {
            os.path.normpath(os.path.join(controller, name))
            for name in ('state', 'audit_logs')
        }
        core_state = os.environ.get('OZMA_C6_CORE_STATE_DIR', '').strip()
        if core_state:
            self.dirs.update(
                os.path.normpath(os.path.join(os.path.abspath(core_state), name))
                for name in ('core', 'keys', 'legacy', 'run')
            )
        self.violations = []
        self.active = True
        self.busy = False
        sys.addaudithook(self.hook)

    def protected(self, path, dir_fd=None):
        try:
            if isinstance(path, int):
                return None
            value = os.fsdecode(os.fspath(path))
        except TypeError:
            return None
        if not os.path.isabs(value):
            base = os.getcwd()
            if isinstance(dir_fd, int) and dir_fd >= 0:
                try:
                    base = os.readlink(f'/proc/self/fd/{dir_fd}')
                except OSError:
                    return None
            value = os.path.join(base, value)
        value = os.path.normpath(value)
        if value in self.files:
            return value
        for directory in self.dirs:
            if value == directory or value.startswith(directory + os.sep):
                return value
        return None

    def hook(self, event, args):
        if not self.active or self.busy:
            return
        args = tuple(args)
        paths = ()
        if event == 'open':
            path, mode, flags = (args + (None, None, None))[:3]
            writing = (isinstance(mode, str) and any(c in mode for c in 'wax+'))
            writing |= isinstance(flags, int) and bool(
                flags & (os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_TRUNC | os.O_APPEND)
            )
            if writing:
                paths = ((path, None),)
        elif event in ('os.rename', 'os.replace', 'os.link'):
            a = args + (None, None, None, None)
            paths = ((a[0], a[2]), (a[1], a[3]))
        elif event in ('os.remove', 'os.rmdir'):
            a = args + (None, None)
            paths = ((a[0], a[1]),)
        elif event in ('os.mkdir', 'os.chmod', 'os.chown', 'os.utime'):
            if args:
                paths = ((args[0], args[-1] if len(args) > 2 else None),)
        elif event == 'os.truncate' and args:
            paths = ((args[0], None),)
        if not paths:
            return
        self.busy = True
        try:
            hit = next((p for p in (self.protected(path, fd) for path, fd in paths) if p), None)
        finally:
            self.busy = False
        if hit:
            violation = f'{event} {hit}'
            self.violations.append(violation)
            raise CoreOwnedStateError(violation)


GUARD = CoreStateGuard()
setattr(sys.modules['__main__'], 'GUARD', GUARD)
setattr(sys.modules['__main__'], 'CoreOwnedStateError', CoreOwnedStateError)


def launcher():
    """The launcher module (it runs as ``__main__``)."""
    return sys.modules['__main__']


async def _body(receive):
    body = b''
    while True:
        message = await receive()
        body += message.get('body', b'')
        if not message.get('more_body'):
            return body


async def _answer(send, status, value):
    payload = json.dumps(value).encode()
    await send({'type': 'http.response.start', 'status': status,
                'headers': [(b'content-type', b'application/json')]})
    await send({'type': 'http.response.body', 'body': payload})


def _run(name, args):
    import pytest
    import c6_plugin
    job = JOBS[name]
    before = len(launcher().GUARD.violations)
    try:
        job['exit'] = int(pytest.main(list(args), plugins=[c6_plugin]))
    except BaseException as error:  # noqa: BLE001 - reported to the driver
        job['exit'] = -1
        job['error'] = repr(error)
    finally:
        job['violations'] = launcher().GUARD.violations[before:]
        job['done'] = True


async def app(scope, receive, send):
    global LOOP
    if scope['type'] == 'http':
        LOOP = asyncio.get_running_loop()
    if scope['type'] == 'lifespan':
        while True:
            message = await receive()
            if message['type'] == 'lifespan.startup':
                await send({'type': 'lifespan.startup.complete'})
            elif message['type'] == 'lifespan.shutdown':
                await send({'type': 'lifespan.shutdown.complete'})
                return
    if scope['type'] != 'http':
        return
    path, method = scope['path'], scope['method']
    if path == '/health':
        await _answer(send, 200, {'ok': True})
        return
    if not path.startswith('/__c6/'):
        await _answer(send, 404, {'detail': 'Not Found'})
        return
    given = dict(scope['headers']).get(b'x-c6-secret', b'')
    if not SECRET or not hmac.compare_digest(given, SECRET.encode()):
        await _answer(send, 403, {'detail': 'forbidden'})
        return
    if path == '/__c6/run' and method == 'POST':
        req = json.loads(await _body(receive) or b'{}')
        name = str(req['name'])
        with _LOCK:
            if any(not j['done'] for j in JOBS.values()):
                await _answer(send, 409, {'detail': 'a job is running'})
                return
            JOBS[name] = {'done': False, 'exit': None, 'violations': []}
        threading.Thread(target=_run, args=(name, req.get('args') or []), daemon=True).start()
        await _answer(send, 202, {'job': name})
        return
    if path == '/__c6/job' and method == 'GET':
        name = parse_qs(scope.get('query_string', b'').decode()).get('name', [''])[0]
        job = JOBS.get(name)
        if job is None:
            await _answer(send, 404, {'detail': 'no such job'})
            return
        await _answer(send, 200, dict(job))
        return
    await _answer(send, 404, {'detail': 'Not Found'})
    await asyncio.sleep(0)
