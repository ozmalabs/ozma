"""HTTP comparisons on a backup of the private worker index. No planners or executors."""
from dataclasses import replace
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import sys
from unittest.mock import patch

os.umask(0o077)
sys.path.insert(0, str(Path(__file__).resolve().parents[7] / 'scripts'))
from shadow_controller_capture import ControllerHarness, IdentityKeyPair, SEED, SCOPE, OTHER_SCOPE
from controller import media_index
from controller.delivery_offers import OfferEvidence, OfferEvidenceKind
from controller.media_optimization import OptimizationPolicy, new_optimization_job
from controller.media_placement import (PlacementCopyReceipt, PlacementJobState, PlacementPolicy,
                                        new_placement_job)

native = Path.cwd() / 'index/native.sqlite'
root = Path.cwd() / 'index/placement'
dest, stage, source = (root / name for name in ('destination', 'staging', 'source'))
sample = source / 'private-sample'


def stale_plans(index):
    # Run against both the oracle copy and the retired worker's actual rows.
    revision = (SCOPE, 'cache', 2)
    assert index.get_placement_policy(SCOPE, 'cache')[1] == 3
    assert index.get_optimization_policy(SCOPE, 'cache')[1] == 3
    common = dict(principal_scope=SCOPE, work_id='movie:stale', source_revision='v1',
                  source_path=sample, staging_root=stage, destination_root=dest,
                  source_offer_id='offer:stale', source_grant_id='private-grant')
    sha = hashlib.sha256(sample.read_bytes()).hexdigest()
    job = new_placement_job(**common, expected_sha256=sha, relative_destination='stale.mkv', max_bytes=4096)
    opt = new_optimization_job(**common, source_sha256=sha, relative_destination='stale.av1',
                               policy_id='cache', policy_revision='2', minimum_free_bytes=4096)
    for create, arg, message in [
        (index.create_placement_jobs, [job], 'Placement policy changed before its jobs could be reserved.'),
        (index.create_optimization_job, opt, 'Optimization policy changed before its job could be reserved.'),
    ]:
        try:
            create(arg, required_policy_revision=revision)
        except media_index.CatalogError as exc:
            assert str(exc) == message, str(exc)
        else:
            raise AssertionError('stale policy accepted')


if sys.argv[1:] == ['verify']:
    stale_plans(media_index.MediaIndex(native))
    print('true')
    sys.exit(0)

for folder in (dest, stage, source):
    folder.mkdir(parents=True)
private = Path.cwd() / 'private/placement-oracle'
private.mkdir()
index = media_index.MediaIndex(native)
src = sqlite3.connect(native)
old = datetime(2025, 12, 1, tzinfo=timezone.utc)
sample.write_bytes(b'demo' * 256)
digest = hashlib.sha256(sample.read_bytes()).hexdigest()
ids = {}


def compact(value):
    return json.dumps(value.to_dict(), sort_keys=True, separators=(',', ':'))


def seed(name, state='planned', attempts=0):
    scope = OTHER_SCOPE if name == 'foreign' else SCOPE
    target = {'retry': 'missing/sub/movie.mkv', 'unsafe': 'alias/movie.mkv'}.get(name, name+'.mkv')
    job = new_placement_job(principal_scope=scope, work_id='movie:'+name, source_offer_id='offer:'+name,
                            source_grant_id='private-grant', source_path=sample, source_revision='v1',
                            expected_sha256=digest, staging_root=stage, destination_root=dest,
                            relative_destination=target, max_bytes=4096, now=old)
    receipt = evidence = None
    if state in ('copied', 'verified', 'evicting', 'evicted'):
        receipt = PlacementCopyReceipt(job.job_id, 'v1', digest, 1024, dest / target, old, False)
        if state != 'copied':
            evidence = OfferEvidence(OfferEvidenceKind.destination_readback, 'v1', old, 'private-evidence')
    job = replace(job, state=PlacementJobState(state), attempts=attempts, copy_receipt=receipt,
                  readback_evidence=evidence, error='copy failed' if state == 'failed' else None)
    ids[name] = job.job_id
    with src:
        src.execute('INSERT INTO media_placement_jobs VALUES(?,?,?,?,?,?,?)',
                    (job.job_id, job.idempotency_key, scope, job.work_id, state, old.isoformat(), compact(job)))
        if state != 'evicted':
            src.execute('INSERT INTO media_placement_reservations VALUES(?,?,?,?,?)',
                        (job.job_id, str(dest), 1024, 'committed' if receipt else 'reserved', old.isoformat()))
    if name == 'occupied':
        (dest / target).write_bytes(b'preserve')
    if name in ('part', 'staged'):
        key = hashlib.sha256(f'{job.job_id}\0{dest / target}'.encode()).hexdigest()[:32]
        (stage / f'.{key}.{name}').write_bytes(b'preserve')


(dest / 'alias').symlink_to(source)
for name in ('foreign', 'clean', 'lost', 'claimed', 'occupied', 'unsafe'):
    seed(name)
for name in ('part', 'staged', 'retry'):
    seed(name, 'failed', 1)
for name in ('copying', 'copied', 'verified', 'evicting', 'evicted'):
    seed(name, name, 1)
seed('attempted', attempts=1)
index.put_placement_policy(PlacementPolicy('cache', OTHER_SCOPE, dest, stage, 'private-series', frozenset()), at=old)
index.put_optimization_policy(OptimizationPolicy('cache', OTHER_SCOPE, stage, dest, (source,), 1000000, 4096), at=old)
optjob = new_optimization_job(principal_scope=OTHER_SCOPE, work_id='movie:foreign', policy_id='cache',
                              policy_revision='1', source_revision='v1', source_path=sample, source_sha256=digest,
                              staging_root=stage, destination_root=dest, relative_destination='private.av1',
                              minimum_free_bytes=4096, now=old)
with src:
    src.execute('INSERT INTO media_optimization_jobs VALUES(?,?,?,?,?,?,?,?)',
                (optjob.job_id, optjob.idempotency_key, OTHER_SCOPE, optjob.work_id, 'planned', 0,
                 old.isoformat(), compact(optjob)))
    src.execute('INSERT INTO media_optimization_reservations VALUES(?,?,?,?,?)',
                (optjob.job_id, str(dest), optjob.max_output_bytes, 'reserved', old.isoformat()))
    src.execute('INSERT INTO media_placement_inventory VALUES(?,?,?,?)', (str(dest), 8, 1, old.isoformat()))
db = sqlite3.connect(private / 'copy.sqlite')
src.backup(db)
src.close()
h = ControllerHarness(private, private / 'copy.sqlite', IdentityKeyPair.from_seed(SEED), 'placement')
base = '/api/v1/media/'
placement = base + 'placement-policies'
optimization = base + 'optimization-policies'
jobs = base + 'placement-jobs'
cases = []
configured = False


class Clock(datetime):
    @classmethod
    def now(cls, tz=None):
        return cls(2026, 1, 1, 12, tzinfo=timezone.utc)


def snapshot():
    tables = ('placement_policies', 'optimization_policies', 'placement_capacity', 'placement_inventory',
              'placement_jobs', 'placement_reservations', 'optimization_jobs', 'optimization_reservations')
    return {name: db.execute(f'SELECT * FROM media_{name} ORDER BY 1,2').fetchall() for name in tables}


def check(method, path, body=None, code=200, *, other=False, admin=False, race=None, lose=False, sql='', swap=''):
    if sql:
        db.executescript(sql)
    scope = 'admin' if admin else ('read' if method == 'GET' else 'write')
    user = 'fixture-user-2' if other else 'fixture-user-1'
    headers = h.auth(user_id=user, scopes=(scope,))['headers']
    headers['Content-Type'] = 'application/json'
    raw = '' if body is None else body if isinstance(body, str) else json.dumps(body)
    expected = []
    if swap:
        (root / swap).rename(root / 'saved')
        (root / swap).symlink_to(root / 'saved')
    try:
        for status in ([code, race] if race else [code]):
            response = h.client.request(method, path, content=raw, headers=headers)
            assert response.status_code == status, (method, path, status, response.status_code, response.text[:300])
            expected.append([status, response.json()])
    finally:
        if swap:
            (root / swap).unlink()
            (root / 'saved').rename(root / swap)
    cases.append(dict(method=method, path=path, raw=raw, user=user, scope=scope, sql=sql, expected=expected,
                      configured=configured, lose=lose, swap=swap, after=snapshot()))


def cancel(name, code=200, **kwargs):
    check('POST', f'{jobs}/{ids.get(name, name)}/cancel', code=code, **kwargs)


def run():
    global configured
    p = dict(selected_series_provider_item_id='series-é', pinned_movie_work_ids=['b', 'a', 'b'],
             required_audio_track_ids=['fr', 'en', 'en'], required_subtitle_track_ids=['sub'],
             evict_out_of_policy=True)
    for path in (placement, optimization, jobs):
        check('GET', path, code=403, other=True)
        check('GET', path+'?principal_scope=viewer%3Afixture-user-2')
    for path, body in [(placement, p), (optimization, {})]:
        check('PUT', path+'/cache', body, 403, other=True)
        check('PUT', path+'/cache', body, 503)
    cancel('clean', 403, other=True)
    configured = True
    for field, value in dict(DESTINATION_ROOT=dest, STAGING_ROOT=stage, SOURCE_ROOTS=source,
                             CAPACITY_BYTES=1000000, MINIMUM_FREE_BYTES=4096).items():
        os.environ['OZMA_MEDIA_PLACEMENT_'+field] = str(value)
    for path, body in [(placement, p), (optimization, {})]:
        url = path+'/cache'
        check('PUT', path+'/bad%20id', body, 422)
        check('PUT', url, '{', 400)
        for folder in ('source', 'staging', 'destination'):
            check('PUT', url, body, 422, swap=folder)
        for change in (dict(destination_root='private-override'), dict(principal_scope=OTHER_SCOPE),
                       dict(expected_revision=True), dict(expected_revision=0), dict(enabled=1)):
            check('PUT', url, {**body, **change}, 422)
        check('PUT', url, dict(body, expected_revision=1), 409, sql='DELETE FROM media_placement_capacity')
        assert db.execute('SELECT capacity_bytes,minimum_free_bytes FROM media_placement_capacity').fetchall() == [(1000000, 4096)]
        check('PUT', url+'?principal_scope=viewer%3Afixture-user-2', body, race=409)
        check('GET', path, admin=True)
        check('PUT', url, body, 409)
        update = dict(body, expected_revision=1, enabled=False)
        check('PUT', url, update, race=409)
        check('PUT', url, update, 409)
        check('GET', path)
    for change in (dict(max_height=0), dict(max_bytes_per_item=-1), dict(minimum_free_bytes=1000000),
                   dict(minimum_free_bytes=-1), dict(required_audio_track_ids=[None]), dict(pinned_movie_work_ids=[' ']),
                   dict(selected_series_provider_item_id=' '), dict(evict_out_of_policy=1)):
        check('PUT', placement+'/bad', {**p, **change}, 422)
    check('PUT', placement+'/bad', {}, 422)
    for change in (dict(minimum_savings_fraction=1), dict(minimum_mean_vmaf=101), dict(max_jobs_per_run=0),
                   dict(max_jobs_per_run=101), dict(minimum_mean_vmaf=True), dict(allowed_source_roots=[])):
        check('PUT', optimization+'/bad', change, 422)
    # All scopes share the capacity budget. Only the combined ledgers exceed it.
    usage = db.execute('SELECT SUM(reserved_bytes) FROM media_placement_reservations').fetchone()[0]
    check('PUT', placement+'/full', p, 409, sql=f'UPDATE media_placement_inventory SET unmanaged_bytes={1000000-4096-usage}')
    check('PUT', optimization+'/full', {}, 409)
    check('PUT', placement+'/alpha', dict(p, minimum_free_bytes=9000, max_height=720), admin=True,
          sql='UPDATE media_placement_inventory SET unmanaged_bytes=8')
    check('PUT', optimization+'/alpha', dict(minimum_savings_fraction=0, minimum_mean_vmaf=100, max_jobs_per_run=100), admin=True)
    for path, body in [(placement, dict(p, expected_revision=2)),
                       (optimization, dict(expected_revision=2, minimum_mean_vmaf=91.5, minimum_savings_fraction=0.5))]:
        check('PUT', path+'/cache', body, lose=True)
        check('GET', path)
        check('PUT', path+'/cache', body, 409)
    for query in ('limit=0', 'limit=101', 'offset=-1', 'offset=1000001', 'limit=bad'):
        check('GET', jobs+'?'+query, code=422)
    check('GET', jobs+'?limit=0&limit=2&offset=1')
    check('GET', jobs+'?offset=1000000')
    cancel('foreign', 404)
    cancel('absent', 404)
    cancel('clean', 409, swap='destination')
    cancel('clean', 409, swap='staging')
    for name in ('unsafe', 'occupied', 'part', 'staged', 'attempted', 'copying', 'copied', 'verified', 'evicting', 'evicted'):
        cancel(name, 409)
    cancel('claimed', 409, sql=f"""UPDATE media_placement_jobs SET state='copying',
        payload=json_set(payload,'$.state','copying','$.attempts',1) WHERE job_id='{ids['claimed']}'""")
    cancel('clean', race=200)
    cancel('retry', admin=True)
    cancel('lost', lose=True)
    check('GET', jobs)
    cancel('lost')
    check('GET', placement)
    check('GET', optimization)


initial = snapshot()
with patch.object(media_index, 'datetime', Clock):
    run()
stale_plans(h.index)
assert snapshot() == cases[-1]['after']
print(json.dumps(dict(initial=initial, cases=cases)))
