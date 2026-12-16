# SPDX-License-Identifier: AGPL-3.0-only
"""C6.1 ownership checks against the live Rust core and Python capability."""
import os
import sys
import asyncio
from pathlib import Path

import httpx
import pytest

from c6_plugin import core_call

CTL = Path.cwd()
API = f"http://{os.environ.get('OZMA_API_HOST', '127.0.0.1')}:{os.environ['OZMA_API_PORT']}"


def launcher():
    return sys.modules['__main__']


def _node(node_id, host='192.0.2.10', **extra):
    import state
    return state.NodeInfo(id=node_id, host=host, port=7331, role='compute', hw='c6',
                          fw_version='1', proto_version=1, proto_major=1,
                          proto_minor=0, **extra)


async def _on_core_loop(coroutine):
    future = asyncio.run_coroutine_threadsafe(
        coroutine, sys.modules['c6_app'].LOOP
    )
    return await asyncio.wrap_future(future)


async def test_app_state_mutators_write_to_core_and_refresh_the_mirror():
    import state
    st = state.AppState()
    await _on_core_loop(st.add_node(
        _node('c6-a._ozma._udp.local.', api_port=7382)
    ))
    got = core_call('nodes.get', {'node_id': 'c6-a._ozma._udp.local.'})
    assert got['host'] == '192.0.2.10'
    assert st.nodes['c6-a._ozma._udp.local.'].api_port == 7382
    await _on_core_loop(st.set_active_node('c6-a._ozma._udp.local.'))
    assert core_call('focus.active')['active_node_id'] == 'c6-a._ozma._udp.local.'
    await _on_core_loop(st.remove_node('c6-a._ozma._udp.local.'))
    assert core_call('nodes.list')['nodes'] == []


async def test_registered_host_is_preserved_in_the_python_mirror():
    import state
    st = state.AppState()
    await _on_core_loop(st.add_node(_node(
        'c6-vm._ozma._udp.local.', host='192.0.2.20', vm_guest_ip='10.0.0.42'
    )))
    view = core_call('nodes.get', {'node_id': 'c6-vm._ozma._udp.local.'})
    node = st.nodes['c6-vm._ozma._udp.local.']
    assert view['host'] == '10.0.0.42'
    assert view['registered_host'] == '192.0.2.20'
    assert node.host == '192.0.2.20' and node.vm_guest_ip == '10.0.0.42'


async def test_capability_node_tokens_stay_in_the_core():
    import node_auth
    import state
    st = state.AppState()
    response = httpx.post(f'{API}/api/v1/nodes/register', json={
        'id': 'c6-tok._ozma._udp.local.', 'host': '192.0.2.30', 'port': 7331,
        'api_port': '7382', 'api_token': 'c6-node-token-1',
    }, timeout=10)
    assert response.status_code == 200, response.text
    await _on_core_loop(launcher().REGISTRY_SHIM.fresh())
    node = st.nodes['c6-tok._ozma._udp.local.']
    assert node.api_token == ''
    assert node_auth.node_api_headers_for_state(node, st) == {}
    assert st.node_tokens.find_by_token('c6-node-token-1') == ''


def test_token_store_mutation_is_ignored_and_not_persisted(tmp_path):
    import state
    st = state.AppState()
    store = st.node_tokens
    store.set('c6-node', 'c6-secret')
    assert store.get('c6-node') == ''
    assert store.find_by_token('c6-secret') == ''
    assert not store.path.exists()


@pytest.mark.c6_expected_refusal
def test_gate_guard_refuses_writes_to_core_owned_state():
    guard = launcher().GUARD
    refused = launcher().CoreOwnedStateError
    targets = [CTL / 'users.json', CTL / 'nodes_meta.json', CTL / 'node_tokens.json',
               CTL / 'mesh_registry.json', CTL / 'state' / 'controller-jwt.key',
               CTL / 'audit_logs' / 'c6.jsonl']
    core_dirs = [Path(d) for d in guard.dirs if '/core-state/core' in d]
    targets += [d / 'c6-probe' for d in core_dirs]
    before = len(guard.violations)
    for path in targets:
        with pytest.raises(refused):
            with open(path, 'a'):
                pass
    with pytest.raises(refused):
        os.replace(CTL / 'c6-probe-src', CTL / 'node_tokens.json')
    assert len(guard.violations) - before == len(targets) + 1
