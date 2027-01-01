import time
from unittest.mock import Mock

import pytest
from fastapi.testclient import TestClient

from controller.api import build_app
from controller.auth import AuthConfig, create_jwt
from controller.intent_status import connection_summary
from controller.scenarios import ScenarioManager
from controller.state import AppState, NodeInfo
from controller.transport import IdentityKeyPair

PATH = "/api/v1/intent/context"
UNKNOWN = {
    'focus_history': [],
    "user_id": None, "origin_device_id": None, "location": None, "active_device_id": None,
    "routes": {"evidence": "unavailable", "active_route_count": None,
               "active_output_count": None, "device_bindings": []},
}


@pytest.fixture
def api(tmp_path, request):
    state = AppState(node_token_store_path=tmp_path / "tokens.json")
    state.nodes["desk"] = NodeInfo("desk", "10.200.0.1", 7331, "compute", "pc", "1", 1,
                                   owner_id="alice", api_token="private")
    state.active_node_id = "desk"
    router = Mock()
    router.list_routes.return_value = [{"active": True, "outputs": ["private", "secret"]}]
    key = IdentityKeyPair.generate()
    app = build_app(state, ScenarioManager(tmp_path / "scenarios.json", state),
                    auth_config=AuthConfig(enabled=getattr(request, "param", True)),
                    jwt_keypair=key, node_api_token="shared", stream_router=router, net_health=router.monitor)

    def jwt(subject, scope="read"):
        return {"Authorization": "Bearer " + create_jwt(key, [scope], subject=subject)}

    with TestClient(app) as client:
        yield client, state, jwt, router


def test_catalogue_and_validation_are_read_only_and_permission_scoped(api):
    client, state, jwt, router = api
    url = '/api/v1/intent/validate'
    catalogue = '/api/v1/intent/capabilities'
    owner = jwt('alice')
    response = client.get(catalogue, headers=owner)
    assert response.status_code == 200 and 'no-store' in response.headers['cache-control']
    assert response.json()['operations'][0]['resources'] == ['node:desk']
    provider = response.json()['operations'][0]
    facts = {fact['key']: fact for fact in provider['facts']}
    assert provider['requires'] == ['read', 'node.use']
    assert facts['latency']['unit'] == 'milliseconds'
    assert facts['app']['consent'] == 'explicit-apps'
    assert facts['contact']['maxAgeMs'] == 60000
    assert facts['bytes']['uses'] == ['Gte', 'max']
    assert 'private' not in response.text and '10.200' not in response.text
    denied_catalogue = client.get(catalogue, headers=jwt('bob')).json()
    assert denied_catalogue['operations'][0]['resources'] == []
    assert denied_catalogue['operations'][0]['optionalApps'] == []
    assert 'node:desk' not in str(denied_catalogue)
    read = {"capability": 'status.apps:blender,krita',"version": '1',"resource": 'node:desk',
                "inputs": [],"output": 'node.status',"effect": 'read',"maxAgeMs": 20000}
    goal = dict(read,capability='collect',resource='request',inputs=[0],output='status.collection')
    graph = {'schema':'ozma.intent.read/1','goal':1,'steps':[read,goal]}
    result = client.post(url,headers=owner,json=graph)
    assert result.status_code == 200, result.text
    assert result.json() == {'valid':True,'schema':graph['schema'],'steps':2}
    assert 'no-store' in result.headers['cache-control']
    assert client.post(url,json=graph).status_code == 401
    denied = client.post(url,headers=jwt('bob'),json=graph)
    assert denied.status_code == 400
    for patch in [{'capability':'status.apps:unknown'}, {'resource':'node:missing'},
                  {'capability':'status.apps:krita,blender'}, {'effect':'write'}]:
        invalid = dict(graph,steps=[read | patch,goal])
        assert client.post(url,headers=owner,json=invalid).json() == denied.json()
    duplicate = dict(graph,goal=2,steps=[read,read,dict(goal,inputs=[0,1])])
    assert client.post(url,headers=owner,json=duplicate).status_code == 400
    assert client.post(url,headers=owner,content=b'{}').status_code == 415
    assert client.post(url,headers=owner,json={'data':'x'*65536}).status_code == 413
    state.nodes['desk'].owner_id = 'bob'
    assert client.post(url,headers=owner,json=graph).status_code == 400
    router.monitor.get_health.assert_not_called()


def test_desktop_app_status_is_explicit_and_filtered(api, monkeypatch):
    import httpx
    client, state, jwt, router = api
    router.monitor.get_health.return_value = None
    node = state.nodes['desk']
    node.api_port = 7382
    state.node_tokens.set('desk', 'fixture-node')
    url = '/api/v1/intent/status?node_id=desk'
    requests = []
    response = {'node_id': 'desk', 'evidence': 'desktop.system_executable', 'found': ['blender'], 'path': 'omit'}

    def reply(request):
        requests.append(request)
        return httpx.Response(200, json=response)

    real = httpx.AsyncClient
    monkeypatch.setattr(httpx, 'AsyncClient', lambda **kw: real(transport=httpx.MockTransport(reply), **kw))
    assert client.get(url, headers=jwt('alice')).status_code == 200
    assert client.get(url+'&apps=other', headers=jwt('alice')).status_code == 400
    url += '&apps=blender'
    assert client.get(url, headers=jwt('bob')).status_code == 404
    assert not requests
    result = client.get(url, headers=jwt('alice')).json()
    assert result['desktop_apps'] == {'evidence': 'desktop.system_executable', 'found': ['blender']}
    assert requests[0].url.path == '/activity/apps'
    assert requests[0].url.params['apps'] == 'blender'
    assert requests[0].headers['authorization'] == 'Bearer fixture-node'
    app_only = client.get(url+'&projection=apps', headers=jwt('alice')).json()
    assert app_only == {'node_id':'desk', 'desktop_apps':result['desktop_apps']}
    response['found'] = ['krita']
    assert 'desktop_apps' not in client.get(url, headers=jwt('alice')).json()
    response.update(node_id='other', found=['blender'])
    assert 'desktop_apps' not in client.get(url, headers=jwt('alice')).json()


def test_core_mode_does_not_use_legacy_token_or_focus_signature(api, monkeypatch):
    from unittest.mock import AsyncMock
    client, state, jwt, router = api
    state.core_node_http = AsyncMock()
    router.monitor.get_health.return_value = None
    monkeypatch.setattr(state.node_tokens, 'get', Mock(side_effect=AssertionError))
    async def activate(node_id):
        assert node_id == 'desk'
    state.set_active_node = activate
    assert client.post('/api/v1/nodes/desk/activate', headers=jwt('alice', 'write')).status_code == 200
    url = '/api/v1/intent/status?node_id=desk&apps=krita,blender'
    state.core_node_http.return_value = Mock(status_code=200, content=b'{"node_id":"desk","evidence":"desktop.system_executable","found":["krita"]}')
    response = client.get(url, headers=jwt('alice'))
    assert response.json()['desktop_apps']['found'] == ['krita']
    state.core_node_http.assert_awaited_once_with('desk', 'GET', '/activity/apps?apps=blender,krita', timeout=2.0)
    state.core_node_http.side_effect = TimeoutError
    response = client.get(url, headers=jwt('alice'))
    assert response.status_code == 200
    assert 'desktop_apps' not in response.json()


def test_status_permissions_and_aggregation(api):
    client, state, jwt, router = api
    url = '/api/v1/intent/status?node_id=desk'
    assert client.get(url).status_code == 401
    assert client.get(url, headers=jwt('alice', 'write')).status_code == 403
    assert client.get(url, headers=jwt('bob')).status_code == 404
    router.monitor.get_health.assert_not_called()
    router.monitor.get_health.return_value = {'node_id': 'desk', 'host': '10.200.0.1'}
    now = time.time()
    router.monitor.get_history.return_value = [(now-i*5, v) for i, v in enumerate([10, 12, -1, 15])]
    response = client.get(url, headers=jwt('alice'))
    assert response.headers['cache-control'] == 'private, no-store'
    data = response.json()
    assert data['last_seen_age_s'] < 60
    assert data['tcp_connect']['current'] == {'successes': 3, 'failures': 1, 'median_ms': 12}
    assert '10.200' not in response.text and 'private' not in response.text
    state.nodes['desk'].host = 'new-host'
    assert client.get(url, headers=jwt('alice')).json()['tcp_connect'] is None
    state.nodes['desk'].owner_id = ''
    assert client.get(url, headers=jwt('alice')).status_code == 404


def test_status_windows_and_staleness():
    assert connection_summary([(979, 1), (1001, 4)], 1000) is None
    data = connection_summary([(999, -1), (980, 30), (979, float('nan')),
                               (940, 2), (930, 4), (920, 6), (880, 10)], 1000)
    assert data['current'] == {'successes': 1, 'failures': 1, 'median_ms': None}
    assert data['previous']['median_ms'] == 4
    assert data['latest_success_age_s'] == 20


def test_scoped_focus_and_unknown_origin(api):
    client, state, jwt, router = api
    assert client.get(PATH).status_code == 401
    assert client.get(PATH, headers=jwt("alice", "write")).status_code == 403
    assert client.post(PATH, headers=jwt("alice", "admin")).status_code == 405
    response = client.get(PATH + "?location=home&origin_device_id=desk", headers={
        **jwt("alice"), "X-Forwarded-For": "10.200.0.1", "X-Device-Id": "desk",
    })
    assert response.headers["cache-control"] == "private, no-store"
    assert response.json() == dict(UNKNOWN, user_id="alice", active_device_id="desk")
    assert client.get(PATH, headers=jwt("bob")).json() == dict(UNKNOWN, user_id="bob")
    assert state.active_node_id == "desk"
    state.nodes["desk"].owner_id = ""
    assert client.get(PATH, headers=jwt("alice")).json() == dict(UNKNOWN, user_id="alice")
    state.nodes["desk"].share_permissions["bob"] = "use"
    assert client.get(PATH, headers=jwt("bob")).json()["active_device_id"] == "desk"
    state.nodes.clear()
    assert client.get(PATH, headers=jwt("bob")).json() == dict(UNKNOWN, user_id="bob")
    router.list_routes.assert_not_called()


def test_global_counts_require_admin_jwt(api):
    client, state, jwt, router = api
    before = vars(state).copy()
    counts = {"evidence": "stream_router.active", "active_route_count": 1,
              "active_output_count": 2, "device_bindings": []}
    assert client.get(PATH, headers=jwt("admin", "admin")).json() == dict(UNKNOWN, routes=counts)
    assert vars(state) == before
    router.list_routes.assert_called_once_with()
    router.list_routes.side_effect = RuntimeError("private")
    assert client.get(PATH, headers=jwt("bob", "admin")).json() == dict(UNKNOWN, user_id="bob")


def test_focus_history_join(api):
    client, state, jwt, _ = api
    state.nodes['second'] = NodeInfo('second', '10.200.0.2', 7331, 'compute', 'pc', '1', 1, owner_id='alice')
    state.active_node_id = None
    for name in ('desk', 'second'):
        result = client.post(f'/api/v1/nodes/{name}/activate', headers=jwt('alice', 'write'))
        assert result.status_code == 200
    history = client.get(PATH, headers=jwt('alice')).json()['focus_history']
    assert len(history) == 1
    assert (history[0]['from_node_id'],history[0]['to_node_id']) == ('desk','second')
    assert history[0]['evidence'] == 'controller.active_node_changed'
    for node in state.nodes.values():
        node.share_permissions['bob']='use'
    assert client.get(PATH,headers=jwt('bob')).json()['focus_history'] == []
    state.nodes['desk'].owner_id='other'
    assert client.get(PATH,headers=jwt('alice')).json()['focus_history'] == []


def test_node_origin_is_exclusive_and_read_only(api):
    client, state, _, router = api
    headers = {"Authorization": "Bearer own-token"}
    state.node_tokens.set("tablet", "own-token")
    assert client.get(PATH, headers=headers).json() == dict(UNKNOWN, origin_device_id="tablet")
    assert client.get("/api/v1/nodes", headers=headers).status_code == 401
    state.node_tokens.set("other", "own-token")
    assert client.get(PATH, headers=headers).status_code == 401
    state.node_tokens.clear("tablet")
    state.node_tokens.set("other", "shared")
    assert client.get(PATH, headers=headers).status_code == 401
    assert client.get(PATH, headers={"Authorization": "Bearer shared"}).status_code == 401
    router.list_routes.assert_not_called()


@pytest.mark.parametrize("api", [False], indirect=True)
def test_disabled_auth_has_no_evidence(api):
    client, _, jwt, router = api
    assert client.get(PATH, headers=jwt("alice", "admin")).json() == UNKNOWN
    router.list_routes.assert_not_called()


def test_mesh_bypass_alone_never_supplies_identity(api, monkeypatch):
    client, _, jwt, router = api
    monkeypatch.setattr("controller.api.is_wireguard_source", lambda *_: True)
    assert client.get(PATH).json() == UNKNOWN
    assert client.get(PATH, headers=jwt("alice")).json() == dict(
        UNKNOWN, user_id="alice", active_device_id="desk",
    )
    assert client.get(PATH, headers={"Authorization": "Bearer invalid"}).status_code == 401
    router.list_routes.assert_not_called()
