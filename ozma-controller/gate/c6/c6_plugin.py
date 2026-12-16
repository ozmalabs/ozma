# SPDX-License-Identifier: AGPL-3.0-only
"""pytest plugin of the C6 gate (loaded by :mod:`c6_app` inside the legacy worker).

* Before each test the core's node registry is emptied (``nodes.list``,
  then ``nodes.remove`` with ``forget_token``), so every test starts from
  an empty core as it started from a fresh ``AppState`` before C6.
* After each test, any write the launcher's guard refused during it is
  attached to the report (``c6_guard`` user property) and, if the test did
  not fail on it already (code that swallows ``OSError``), fails the test:
  a legacy path that writes core-owned state fails loudly.
* Seeding adapter (gate only): many tests build main.py's registry by hand
  (``state.nodes[id] = NodeInfo(..., api_token=...)``, then
  ``state.nodes[id].api_port = ...``). In the legacy capability that
  registry is the core's and main.py's writes are refused, so the adapter
  puts what the test wrote *into the core* instead: ``nodes.upsert`` with
  the node's registration fields, its token through the core's
  ``PUT /api/v1/nodes/{id}/token`` (``DELETE`` for an empty one), a removal
  through ``nodes.remove``, then the mirror is refreshed. The test then
  runs its real assertions against the core-owned registry and tokens.
  Registry updates with a core route (including node ownership) go through
  that route. Field writes the core has no write path for (for example
  ``last_seen``) stay refused.
"""
import asyncio
import json
import os
import sys

import pytest

TIMEOUT = 30
API = f"http://{os.environ.get('OZMA_API_HOST', '127.0.0.1')}:{os.environ.get('OZMA_API_PORT', '0')}"


def pytest_configure(config):
    config.addinivalue_line('markers', 'c6_expected_refusal: the test writes core-owned state on purpose')


def _launcher():
    return sys.modules['__main__']


def core_call(method, args=None):
    """A core call from the test thread, run on the core connection's loop."""
    shim = _launcher().REGISTRY_SHIM
    loop = sys.modules['c6_app'].LOOP
    future = asyncio.run_coroutine_threadsafe(shim.call(method, args or {}), loop)
    return future.result(TIMEOUT)


def _reset_core():
    for node in core_call('nodes.list').get('nodes') or []:
        core_call('nodes.remove', {'node_id': node['id'], 'forget_token': True})


@pytest.fixture(autouse=True)
def c6_core_state(request):
    guard = _launcher().GUARD
    _reset_core()
    before = len(guard.violations)
    yield
    new = guard.violations[before:]
    if new and request.node.get_closest_marker('c6_expected_refusal') is None:
        request.node.user_properties.append(('c6_guard', json.dumps(new)))
        rep = getattr(request.node, 'c6_call_report', None)
        if rep is None or not rep.failed:
            pytest.fail(f'core-owned state written (refused by the C6 guard): {new}', pytrace=False)


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item, call):
    outcome = yield
    rep = outcome.get_result()
    if rep.when == 'call':
        item.c6_call_report = rep


# ── Seeding adapter ─────────────────────────────────────────────────────────

def _fresh():
    shim = _launcher().REGISTRY_SHIM
    asyncio.run_coroutine_threadsafe(
        shim.fresh(), sys.modules['c6_app'].LOOP
    ).result(TIMEOUT)


def _token(node_id, token):
    import urllib.parse
    import httpx
    url = f"{API}/api/v1/nodes/{urllib.parse.quote(node_id, safe='')}/token"
    r = httpx.put(url, json={'token': token}, timeout=10) if token else httpx.delete(url, timeout=10)
    if r.status_code != 200:
        raise AssertionError(f'C6 seeding adapter: core token route answered {r.status_code}: {r.text}')


def _owner(node_id, user_id):
    import urllib.parse
    import httpx
    url = f"{API}/api/v1/nodes/{urllib.parse.quote(node_id, safe='')}/owner"
    r = httpx.put(url, json={'user_id': user_id}, timeout=10)
    if r.status_code != 200:
        raise AssertionError(f'C6 seeding adapter: core owner route answered {r.status_code}: {r.text}')


def _upsert(node, **changes):
    L = _launcher()
    fields = {}
    for k in L.REGISTRATION_FIELDS:
        v = changes[k] if k in changes else getattr(node, k, None)
        if v is None:
            continue
        fields[k] = list(v) if isinstance(v, (list, tuple, set)) else v
    source = 'auto-configure' if getattr(node, 'direct_registered', False) else 'mdns'
    core_call('nodes.upsert', {'node': fields, 'source': source})


def _install_adapter():
    L = _launcher()
    shim = L.REGISTRY_SHIM
    import state
    if getattr(shim, '_c6_adapter_installed', False):
        return
    class MirrorNodes(dict):
        def __init__(self, *args, **kwargs):
            super().__init__()
            self.mirroring = True
            self.update(*args, **kwargs)
            self.mirroring = False

        def __setitem__(self, key, node):
            super().__setitem__(key, node)
            if not self.mirroring:
                _upsert(node)
                token = str(getattr(node, 'api_token', '') or '')
                if token:
                    _token(node.id, token)
                _fresh()

        def update(self, *args, **kwargs):
            values = dict(*args, **kwargs)
            for key, value in values.items():
                self[key] = value

        def clear(self):
            if not self.mirroring:
                for key in list(self):
                    self.pop(key)
                return
            super().clear()

        def pop(self, key, *default):
            value = dict.get(self, key)
            if value is None:
                if default:
                    return default[0]
                raise KeyError(key)
            super().pop(key)
            if not self.mirroring:
                core_call('nodes.remove', {'node_id': key, 'forget_token': False})
                _fresh()
            return value

        def __delitem__(self, key):
            if key not in self:
                raise KeyError(key)
            self.pop(key)

    original_init = state.AppState.__init__
    original_apply = shim._apply
    original_setattr = state.NodeInfo.__setattr__
    _ORIGINALS[:] = [
        (state.AppState, '__init__', original_init),
        (state.NodeInfo, '__setattr__', original_setattr),
        (shim, '_apply', original_apply),
    ]

    def app_state_init(self, *args, **kwargs):
        original_init(self, *args, **kwargs)
        self.nodes = MirrorNodes(self.nodes)
        shim.app_state = self

    def apply(snap):
        nodes = getattr(shim.app_state, 'nodes', None)
        if isinstance(nodes, MirrorNodes):
            nodes.mirroring = True
        try:
            return original_apply(snap)
        finally:
            if isinstance(nodes, MirrorNodes):
                nodes.mirroring = False

    def setattr_(self, name, value):
        if getattr(shim, '_c6_mirroring', False):
            return original_setattr(self, name, value)
        original_setattr(self, name, value)
        app_state = shim.app_state
        node_id = getattr(self, 'id', None)
        registered = (
            app_state is not None
            and node_id is not None
            and app_state.nodes.get(node_id) is self
        )
        if registered and name in L.REGISTRATION_FIELDS:
            _upsert(self, **{name: value})
            _fresh()
        elif registered and name == 'api_token':
            _token(self.id, str(value or ''))
            _fresh()
        elif registered and name == 'owner_id':
            _owner(self.id, str(value or ''))
            _fresh()

    def apply_with_guard(snap):
        shim._c6_mirroring = True
        try:
            return apply(snap)
        finally:
            shim._c6_mirroring = False

    state.AppState.__init__ = app_state_init
    state.NodeInfo.__setattr__ = setattr_
    shim._apply = apply_with_guard
    shim._c6_adapter_installed = True


_ORIGINALS = []


def _remove_adapter():
    # The legacy ASGI worker serves multiple gate jobs in one process. Keep
    # the adapter installed between pytest sessions so later core refreshes
    # cannot mutate an old MirrorNodes instance back into the core.
    return None


def pytest_sessionstart(session):
    # The C6 owner tests check main.py's writes are refused: no adapter there.
    if not any('test_c6_owner' in str(a) for a in session.config.args):
        _install_adapter()


def pytest_sessionfinish(session, exitstatus):
    _remove_adapter()
