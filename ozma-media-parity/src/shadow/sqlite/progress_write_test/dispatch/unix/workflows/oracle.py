"""Real HTTP handlers and SQLite transitions; hold queued work without executing it."""
import asyncio
from copy import deepcopy
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import sqlite3
import sys
from unittest.mock import patch

os.umask(0o077)
sys.path.insert(0, str(Path(__file__).resolve().parents[7] / 'scripts'))
from shadow_controller_capture import ControllerHarness, IdentityKeyPair, SEED
from controller import api, media_index, media_workflow
from fastapi.testclient import TestClient

private = Path.cwd() / 'private/workflow-oracle'
private.mkdir()
db = sqlite3.connect(private / 'copy.sqlite')
src = sqlite3.connect('file:index/native.sqlite?mode=rw', uri=True)
src.backup(db)
src.close()
h = ControllerHarness(private, private / 'copy.sqlite', IdentityKeyPair.from_seed(SEED), 'workflows')
state = h.app.state
state.media_index = h.index
state.media_workflow_runtime = None
generation = 1
state.media_workflow_worker_id = 'fixture-1'
queue = []


class Clock(datetime):
    @classmethod
    def now(cls, tz=None):
        return cls(2026, 1, 1, 12, tzinfo=timezone.utc)


class HeldQueue:
    def __getattr__(self, name):
        return getattr(asyncio, name)

    def create_task(self, coro, *, name):
        coro.close()
        assert name.startswith('media-workflow-')
        queue.append(name.removeprefix('media-workflow-'))
        return asyncio.get_running_loop().create_future()


alice, bob = 'fixture-user-1', 'fixture-user-2'
base = '/api/v1/media/workflows/jobs'
cases = []


def definition(user=alice, start=None):
    bindings = [dict(binding_id='input', provider='tuner' if start else 'fixture',
                     resource_id='synthetic-input', scopes=['capture']),
                dict(binding_id='processor', provider='fixture', resource_id='synthetic-processor', scopes=['process'])]
    steps = []
    for kind in ('capture', 'process', 'index', 'sharing', 'serve'):
        step = dict(step_id=kind, kind=kind, action=kind)
        if steps:
            step['input_step_ids'] = [steps[-1]['step_id']]
        if kind in ('capture', 'process'):
            step.update(binding_id='input' if kind == 'capture' else 'processor', required_scopes=[kind],
                        max_input_bytes=100, max_output_bytes=100, max_runtime_seconds=120)
        if kind == 'sharing':
            step['sharing_policy_ref'] = 'policy://fixture'
        if kind == 'capture' and start:
            step.update(action='tuner_record', config=dict(channel_id='demo', start_utc=start, duration_seconds=120))
        steps.append(step)
    return dict(workflow_id='demo', revision='v1', principal_scope='user:'+user,
                capture_kind='tuner_record' if start else 'provider_capture', bindings=bindings, steps=steps)


def snapshot():
    return {t: db.execute(f'SELECT * FROM {t} ORDER BY 1').fetchall() for t in
            ('media_workflow_jobs', 'media_tuner_reservations', 'media_workflow_worker_leases')}


def check(path='', code=200, *, body=None, user=alice, admin=False, race=None, lose=False, sql=''):
    global generation
    if sql:
        db.executescript(sql)
    method = 'GET' if body is None else 'POST'
    permission = 'read' if method == 'GET' else 'write'
    scope = 'admin' if admin else permission
    headers = h.auth(user_id=user, scopes=(scope,))['headers']
    expected = []
    client = TestClient(h.app, raise_server_exceptions=False) if code == 500 else h.client
    for status in ([code, race] if race else [code]):
        response = client.request(method, base+path, headers=headers, json=body)
        assert response.status_code == status, (method, path, status, response.status_code, response.text[:400])
        expected.append([status, response.text if status == 500 else response.json()])
    cases.append(dict(path=base+path, method=method, body=body, user=user, scope=scope, sql=sql,
                      expected=expected, after=snapshot(), lose=lose, queue=list(queue),
                      configured=state.media_workflow_runtime is not None))
    if lose:
        generation += 1
        state.media_workflow_worker_id = f'fixture-{generation}'
        state.media_workflow_task_ids.clear()
        state.media_workflow_tasks.clear()
    return expected[0][1]


def submit(trigger, start=None, user=alice, **kwargs):
    data = dict(workflow=definition(user, start), trigger_key=trigger)
    return '/' + check('', 202, body=data, user=user, **kwargs)['job']['job_id']


def action(job, verb, code, **kwargs):
    return check(job+'/'+verb, code, body=kwargs.pop('body', {}), **kwargs)


def run():
    check()
    for query in ('limit=0', 'limit=501', 'state=other', 'limit=bad'):
        check('?'+query, 422)
    check('/missing', 404)
    # The controller references CatalogError before its local import on this path.
    assert check('', 500, body={}) == 'Internal Server Error'
    check('', 422, body=dict(workflow=definition(bob), trigger_key='owner'))
    check('', 422, body=dict(workflow=definition(), trigger_key=' '))
    flow = definition()
    for field, value in [('steps', []), ('version', 2), ('workflow_id', 'bad id')]:
        check('', 422, body=dict(workflow={**flow, field: value}, trigger_key='bad'))
    for field, value in [('max_output_bytes', 0), ('required_scopes', ['other']), ('config', {'token': 'sentinel'})]:
        invalid = deepcopy(flow)
        invalid['steps'][0][field] = value
        check('', 422, body=dict(workflow=invalid, trigger_key='bad'))
    for field, value in [('duration_seconds', 0), ('recurrence', 'daily')]:
        invalid = definition(start='2026-01-01T12:00:00Z')
        invalid['steps'][0]['config'][field] = value
        check('', 422, body=dict(workflow=invalid, trigger_key='bad-tuner'))
    primary = submit('sample-é', race=202)
    changed = deepcopy(flow)
    changed['steps'][0]['max_output_bytes'] = 200
    check('', 409, body=dict(workflow=changed, trigger_key='sample-é'))
    other = submit('sample-é', user=bob)
    assert primary != other
    check(primary, user=bob, code=404)
    check(other, 404)
    check('?principal_scope=user:fixture-user-2', admin=True)
    check('?principal_scope=user:fixture-user-1', user=bob)
    for verb in ('dispatch', 'resume'):
        action(primary, verb, 503)
    state.media_workflow_runtime = object()
    for verb in ('cancel', 'dispatch', 'resume'):
        action(primary, verb, 404, user=bob)
    action('/missing', 'resume', 409)
    action(primary, 'resume', 404)
    action(primary, 'reconsider', 422)
    action(primary, 'reconsider', 404, body={'expected_revision': 0})
    check(primary)
    action(primary, 'dispatch', 202, race=409)
    action(primary, 'resume', 409)
    for status in ('failed', 'partial', 'running'):
        path = submit(status)
        sql = f"""UPDATE media_workflow_jobs SET state='{status}', revision=1,
            payload=json_set(payload,'$.state','{status}','$.revision',1) WHERE job_id='{path[1:]}'"""
        action(path, 'resume', 404 if status == 'running' else 409, sql=sql)
        action(path, 'dispatch', 404)
        if status == 'running':
            action(path, 'cancel', 200, race=200)
    start = '2026-01-01T12:00:00Z'
    first = submit('initial', start, lose=True)
    check(first)
    assert submit('initial', start) == first
    action(primary, 'dispatch', 409)
    action(primary, 'resume', 409)
    # A new explicit dispatch can take over an expired claim. No scheduler runs.
    action(primary, 'dispatch', 202, sql=f"UPDATE media_workflow_worker_leases SET lease_until='2026-01-01T12:00:00+00:00' WHERE job_id='{primary[1:]}'")
    conflict = submit('overlap', start, user=bob)
    action(conflict, 'dispatch', 409, user=bob)
    action(conflict, 'reconsider', 422, body={'expected_revision': '0'}, user=bob)
    action(conflict, 'reconsider', 404, body={'expected_revision': 0})
    action(conflict, 'reconsider', 200, body={'expected_revision': 0}, user=bob, race=404)
    action(first, 'cancel', 200, lose=True)
    check(first)
    action(first, 'cancel', 200)
    action(first, 'dispatch', 404)
    check('?state=planned&limit=20')
    check('?state=cancelled')
    action(conflict, 'reconsider', 404, body={'expected_revision': 0}, user=bob)
    action(conflict, 'reconsider', 200, body={'expected_revision': 1}, user=bob, lose=True)
    check(conflict, user=bob)
    action(conflict, 'dispatch', 202, user=bob, lose=True)
    check(conflict, user=bob)
    action(conflict, 'dispatch', 409, user=bob)
    future = submit('future', '2026-01-01T12:02:00Z')
    action(future, 'dispatch', 409)
    past = submit('past', '2026-01-01T11:58:00Z')
    action(past, 'dispatch', 409)
    action(past, 'dispatch', 409)
    check(past)
    action(future, 'dispatch', 409, sql=f"DELETE FROM media_tuner_reservations WHERE workflow_job_id='{future[1:]}'")
    check('?limit=2&state=planned')
    check('?limit=1&limit=500')
    action(other, 'resume', 404, user=bob, lose=True)
    check(other, user=bob)


with patch.object(media_index, 'datetime', Clock), patch.object(media_workflow, 'datetime', Clock), \
        patch.object(api, 'datetime', Clock), patch.object(api, 'asyncio', HeldQueue()):
    run()
print(json.dumps(cases))
