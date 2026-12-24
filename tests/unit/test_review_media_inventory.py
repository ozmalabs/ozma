"""Regression checks for read-only K-media inventory comparisons."""

from copy import deepcopy
import json
import os
import subprocess
import sys

import pytest

from scripts import review_media_inventory as review


def test_extra_policy_grant_requires_review(tmp_path, monkeypatch):
    path = tmp_path / 'capabilities/local-policy.json'
    path.parent.mkdir()
    path.write_text('{"credential_routes":{"media":["stream"]}}')
    monkeypatch.setattr(review, 'CANDIDATE_POLICY', review.digest(path))
    review.verify_candidate_policy(tmp_path, 'default')
    path.write_text('{"credential_routes":{"media":["stream"],"other":["stream"]}}')
    with pytest.raises(ValueError, match='unreviewed candidate policy'):
        review.verify_candidate_policy(tmp_path, 'opt-in')


@pytest.fixture
def candidate_outputs(tmp_path):
    hashes = {}
    for rel in review.REVIEW_OUTPUTS:
        path = tmp_path / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(rel)
        hashes[rel] = review.digest(path)
    assert len(hashes) == 16
    review.verify_outputs(tmp_path, hashes, 'default')
    return hashes


@pytest.mark.parametrize('rel', sorted(review.REVIEW_OUTPUTS))
def test_every_output_digest_is_checked(tmp_path, candidate_outputs, rel):
    (tmp_path / rel).write_text('changed')
    with pytest.raises(ValueError, match='digest mismatch'):
        review.verify_outputs(tmp_path, candidate_outputs, 'opt-in')


def test_output_names_are_fixed(tmp_path, candidate_outputs):
    candidate_outputs['../foreign'] = candidate_outputs.pop('capabilities/index.json')
    with pytest.raises(ValueError, match='output inventory'):
        review.verify_outputs(tmp_path, candidate_outputs, 'default')


def test_reject_linked_output_with_correct_digest(tmp_path, candidate_outputs):
    path = tmp_path / 'docs/controller-migration/ownership-map.md'
    path.symlink_to(path.rename(tmp_path / 'copy'))
    with pytest.raises(ValueError, match='symlink'):
        review.verify_outputs(tmp_path, candidate_outputs, 'default')


@pytest.fixture
def revision_inputs(tmp_path):
    head = '1234567890abcdef' * 2 + '12345678'
    capture = tmp_path / 'recaptured-m0'
    capture.mkdir()
    maps = tmp_path / 'docs/controller-migration'
    maps.mkdir(parents=True)
    hashes = {}
    for name in ('capability-map.json', 'ownership-map.json', 'callback-graph.json'):
        path = maps / name
        path.write_text(json.dumps({'inventory': {'ozma_head': head}}))
        hashes[path.relative_to(tmp_path).as_posix()] = review.digest(path)
    (capture / 'ownership-map.json').write_bytes((maps / 'ownership-map.json').read_bytes())
    return tmp_path, capture, {'git': {'head': head}}, hashes


def test_revisions_use_capture_not_live_head(revision_inputs):
    for label in ('default', 'opt-in'):
        inventory = review.verify_revisions(*revision_inputs, label)
        assert inventory['ozma_head'] == revision_inputs[2]['git']['head']


@pytest.mark.parametrize('git', [None, {}, {'head': 123}, {'head': '0' * 40},
                                 {'head': 'g' * 40}, {'head': '123456789'}])
def test_invalid_snapshot_revision(revision_inputs, git):
    revision_inputs[2]['git'] = git
    with pytest.raises(ValueError, match='invalid snapshot.git.head'):
        review.verify_revisions(*revision_inputs, 'default')


@pytest.mark.parametrize('label', ['default', 'opt-in'])
@pytest.mark.parametrize('name', ['capability-map.json', 'ownership-map.json', 'callback-graph.json'])
@pytest.mark.parametrize('head', [None, '123456789', 'bad', 'a' * 40])
def test_reject_missing_bad_or_mixed_map_revision(revision_inputs, label, name, head):
    root, capture, _, hashes = revision_inputs
    rel = f'docs/controller-migration/{name}'
    path = root / rel
    path.write_text(json.dumps({'inventory': {} if head is None else {'ozma_head': head}}))
    # Even a digest-consistent artifact may have been generated after a commit.
    hashes[rel] = review.digest(path)
    if name == 'ownership-map.json':
        (capture / name).write_bytes(path.read_bytes())
    with pytest.raises(ValueError, match=f'{label}: {name} ozma_head .*snapshot.git.head'):
        review.verify_revisions(*revision_inputs, label)


def test_reject_mixed_recaptured_ownership(revision_inputs):
    (revision_inputs[1] / 'ownership-map.json').write_text(
        json.dumps({'inventory': {'ozma_head': 'a' * 40}}))
    with pytest.raises(ValueError, match='opt-in: recaptured ownership-map.json'):
        review.verify_revisions(*revision_inputs, 'opt-in')


@pytest.mark.parametrize('variant', ['commands', 'commands_opt_in'])
@pytest.mark.parametrize('rc', [1, None, False])
def test_reject_failed_openapi_postcheck(tmp_path, variant, rc):
    commands = {'openapi_generate': {'returncode': 0}, 'openapi_check_after': {'returncode': 0}}
    report = {
        'schema': review.prep.REPORT_SCHEMA, 'as_of_date': '2026-12-24',
        'media_abi16_candidate': True, 'live_calls': False, 'snapshot': {},
        'commands': commands, 'commands_opt_in': deepcopy(commands),
    }
    report[variant]['openapi_check_after']['returncode'] = rc
    (tmp_path / 'report.json').write_text(json.dumps(report))
    with pytest.raises(ValueError, match=f'{variant}: openapi_check_after failed'):
        review.review(tmp_path)


@pytest.fixture(scope='module')
def checkout_snapshot():
    inventory, count, rows = review.prep.controller_inventory_from_snapshot(review.ROOT)
    inputs = review.snapshot_sources(review.ROOT)['input_hashes']
    assert count == 379 and len(inputs) == 61
    return {'observed_controller_inventory_sha256': inventory,
            'observed_controller_file_count': count,
            'controller_file_hashes': {row['path']: row['sha256'] for row in rows},
            'input_hashes': {name: review.digest(path) for name, path in inputs.items()}}


def test_complete_snapshot(checkout_snapshot):
    review.verify_snapshot(review.ROOT, checkout_snapshot)


@pytest.mark.parametrize('source', ['scripts/gen-controller-openapi.py',
                                    'tools/controller_migration/openapi_working_tree.py',
                                    'capabilities/local-policy.json',
                                    'docs/media-migration/m0/fixtures/provider-rpc.json',
                                    'capabilities/media/fixtures/m0/catalog.json',
                                    'docs/controller-migration/ownership-map.md',
                                    'docs/media-fulfilment-plan.md', None])
def test_reject_superseded_source(tmp_path, checkout_snapshot, source):
    commands = {key: {'returncode': 0} for key in (
        'openapi_generate', 'openapi_check_after', 'manifest_generate')}
    snapshot = deepcopy(checkout_snapshot)
    inputs = snapshot['input_hashes' if source else 'controller_file_hashes']
    source = source or next(iter(inputs))
    inputs[source] = '0' * 64
    report = {
        'schema': review.prep.REPORT_SCHEMA, 'as_of_date': '2026-12-24',
        'media_abi16_candidate': True, 'live_calls': False,
        'snapshot': snapshot,
        'commands': commands, 'commands_opt_in': commands, 'receiver_opt_in': {'status': 'captured'},
    }
    (tmp_path / 'report.json').write_text(json.dumps(report))
    with pytest.raises(ValueError, match=f'stale input: {source}'):
        review.review(tmp_path)


@pytest.mark.parametrize('field', ['input_hashes', 'controller_file_hashes'])
@pytest.mark.parametrize('change', ['missing', 'extra', '/etc/passwd', '../outside',
                                    'docs/../docs/openapi-controller.json', './alias',
                                    'invalid-map', None, 123, 'a' * 63, 'A' * 64, 'z' * 64])
def test_invalid_snapshot_rejected_before_hashing(checkout_snapshot, monkeypatch, field, change):
    snapshot = deepcopy(checkout_snapshot)
    inputs = snapshot[field]
    name = next(iter(inputs))
    if change == 'missing':
        del inputs[name]
    elif change == 'extra':
        inputs['unrelated'] = inputs[name]
    elif change == 'invalid-map':
        snapshot[field] = []
    elif isinstance(change, str) and '/' in change:
        inputs[change] = inputs.pop(name)
    else:
        inputs[name] = change
    monkeypatch.setattr(review, 'digest', lambda path: pytest.fail(f'opened {path}'))
    with pytest.raises(ValueError, match=f'{field}|invalid input digest'):
        review.verify_snapshot(review.ROOT, snapshot)


@pytest.mark.parametrize('value', [378, 379.0, True, None])
def test_wrong_controller_count(checkout_snapshot, value):
    with pytest.raises(ValueError, match='controller file count'):
        review.verify_snapshot(review.ROOT, dict(checkout_snapshot, observed_controller_file_count=value))


@pytest.mark.parametrize('field', ['input_hashes', 'controller_file_hashes'])
def test_duplicate_recorded_path(tmp_path, field):
    report = tmp_path / 'report.json'
    report.write_text('{"snapshot":{"' + field + '":{"a":"bad","\\u0061":"good"}}}')
    with pytest.raises(ValueError, match='duplicate JSON key'):
        review.review(tmp_path)


@pytest.mark.parametrize('link', ['controller', 'controller/pkg', 'controller/pkg/main.py',
                                  'docs', 'docs/openapi-controller.json'])
def test_snapshot_symlinks_never_read(tmp_path, monkeypatch, link):
    root = tmp_path / 'repo'
    for rel in ('controller/pkg/main.py', 'docs/openapi-controller.json'):
        path = root / rel
        path.parent.mkdir(parents=True)
        path.touch()
    target = tmp_path / 'outside'
    (root / link).rename(target)
    (root / link).symlink_to(target)
    monkeypatch.setattr(review, 'digest', lambda path: pytest.fail(f'opened {path}'))
    with pytest.raises(ValueError, match='symlink'):
        review.verify_snapshot(root, {})


@pytest.mark.parametrize('entry_point', ['shared', 'working-tree'])
def test_included_multimethod_openapi_stable_across_processes(entry_point):
    # Exercise the generator's pre-OpenAPI hook with an actual nested router.
    # Hash randomization is set at interpreter startup, before FastAPI imports.
    code = '''
import json
import importlib.util
import sys
import warnings
from fastapi import APIRouter, FastAPI
from tools.controller_migration.openapi_working_tree import _load_generator

app = FastAPI()
@app.api_route('/flat', methods=['GET', 'DELETE'])
def flat():
    return None
parent, child = APIRouter(), APIRouter()
@child.api_route('/ext/{item}', methods=['GET', 'PUT', 'POST', 'DELETE'])
def dispatch(item: str) -> dict[str, str]:
    return {'item': item}
@child.get('/fixed', operation_id='keep_this_id')
def fixed():
    return None
parent.include_router(child, prefix='/components')
app.include_router(parent, prefix='/api')
if sys.argv[1] == 'shared':
    loader = importlib.util.spec_from_file_location('shared', 'scripts/gen-controller-openapi.py')
    gen = importlib.util.module_from_spec(loader)
    loader.loader.exec_module(gen)
else:
    gen = _load_generator()
gen._stabilise_operation_ids(app)
warnings.filterwarnings('ignore', message='Duplicate Operation ID.*')
spec = app.openapi()
gen._dedupe_operation_ids(spec)
print(json.dumps(spec, sort_keys=True))
'''
    outputs = [subprocess.check_output(
        [sys.executable, '-B', '-c', code, entry_point], cwd=review.ROOT,
        env=dict(os.environ, PYTHONHASHSEED=seed),
    ) for seed in ('1', '2')]
    assert outputs[0] == outputs[1]
    paths = json.loads(outputs[0])['paths']
    assert paths['/flat']['get']['operationId'] == 'flat_flat_delete_get'
    assert paths['/api/components/fixed']['get']['operationId'] == 'keep_this_id'
    for method in ('delete', 'get', 'post', 'put'):
        assert paths['/api/components/ext/{item}'][method]['operationId'] == (
            f'dispatch_api_components_ext__item__delete_{method}')


def tracked():
    return review.load(review.ROOT / review.MEDIA / 'manifest.json')['manifest']


@pytest.mark.parametrize('receiver', [False, True])
def test_operation_deltas_include_unexpected_removal_and_scope_change(receiver):
    old = review.operations(tracked())
    new = deepcopy(old)
    expected = review.prep.EXPECTED_NEW_ROUTES.copy()
    if receiver:
        expected.update(review.prep.EXPECTED_RECEIVER_ROUTES)
    for (method, path), route in expected.items():
        new[f'{method} {path}'] = {'scope': route['scope']}
    assert review.route_review(old, new, receiver)['unexpected'] == []
    removed = 'HEAD /api/v1/media/offers/{offer_id}/content'
    changed = 'POST /api/v1/media/progress'
    added = 'GET /api/v1/media/playback'
    del new[removed]
    new[changed]['scope'] = 'read'
    new[added]['scope'] = 'write'
    result = review.route_review(old, new, receiver)
    assert result['unexpected'] == sorted([removed, changed, added])
    diff = result['route_delta']
    assert diff['removed'] == {removed: old[removed]}
    assert diff['changed'][changed]['before']['scope'] == 'write'
    assert diff['changed'][changed]['after']['scope'] == 'read'
    assert diff['added'][added]['scope'] == 'write'


def test_ordered_credentials_and_resource_details_are_significant():
    manifest = tracked()
    old = review.operations(manifest)
    new = deepcopy(old)
    stream = 'GET /emby/Videos/{item_id}/stream'
    new[stream]['credential']['sources'].reverse()
    assert stream in review.route_review(old, new, True)['unexpected']
    leases = review.indexed(manifest['resources'])
    edited = deepcopy(leases)
    edited['kodi']['egress']['profile'] = 'other'
    assert list(review.delta(leases, edited)['changed']) == ['kodi']


@pytest.mark.parametrize('methods', [[], 'GET', ['GET', 'GET']])
def test_malformed_methods(methods):
    manifest = tracked()
    manifest['routes'][0]['methods'] = methods
    with pytest.raises(ValueError):
        review.operations(manifest)


@pytest.mark.parametrize('label,meta', [('default', 'analysis'), ('opt-in', 'receiver_opt_in')])
def test_missing_malformed_or_tampered_variant(tmp_path, label, meta):
    rec = {'verified': True, 'variant': label, 'capture_returncode': 0,
           'check_returncode': 0, 'status': 'recaptured'}
    report = {'candidate_m0_recapture': {label: rec}}
    with pytest.raises(KeyError, match=meta):
        review.verify_variant(tmp_path, report, label)
    report[meta] = {'media_abi16_candidate': True, 'candidate_output_hashes': {
        'capabilities/media/manifest.json': '0' * 64}}
    root = tmp_path / 'candidate'
    if label == 'opt-in':
        root /= label
    path = root / review.MEDIA / 'manifest.json'
    with pytest.raises(ValueError, match='output inventory'):
        review.verify_variant(tmp_path, report, label)
    hashes = report[meta]['candidate_output_hashes']
    for rel in review.REVIEW_OUTPUTS - hashes.keys():
        other = root / rel
        other.parent.mkdir(parents=True, exist_ok=True)
        other.write_text('{}')
        hashes[rel] = review.digest(other)
    with pytest.raises(FileNotFoundError):
        review.verify_variant(tmp_path, report, label)
    path.write_text(json.dumps(tracked()))
    with pytest.raises(ValueError, match='digest mismatch'):
        review.verify_variant(tmp_path, report, label)
    rec['check_returncode'] = 1
    with pytest.raises(ValueError, match='unverified recapture'):
        review.verify_variant(tmp_path, report, label)


def test_signoff_baseline_against_tracked_files():
    media = review.ROOT / review.MEDIA
    result = review.surface(review.ROOT, tracked(), review.load(media / 'inventory.json'),
                            review.load(media / 'overrides.json'))
    assert result['scopes'] == {'read': 24, 'write': 18, 'admin': 1, 'none': 87}
    assert sorted(g['count'] for g in result['auth_none']) == [2, 2, 13, 70]
    assert result['provider_table_matches'] and not result['override_mismatches']
    assert result['policy_matches'] and not any(result['signoff_delta'].values())
    assert len(result['exports']) == 14


def test_override_source_order_drift_is_identified_by_operation():
    media = review.ROOT / review.MEDIA
    overrides = review.load(media / 'overrides.json')
    key = 'GET /Videos/{item_id}/stream'
    overrides['routes'][key]['credential']['sources'].reverse()
    result = review.surface(review.ROOT, tracked(), review.load(media / 'inventory.json'), overrides)
    assert result['override_mismatches'] == [key + ': credential']


def test_bad_report_cli_fails_without_evidence(tmp_path, monkeypatch, capsys):
    (tmp_path / 'report.json').write_text('[]')
    monkeypatch.setattr('sys.argv', ['review_media_inventory.py', str(tmp_path)])
    with pytest.raises(SystemExit) as error:
        review.main()
    assert error.value.code == 2
    output = capsys.readouterr()
    assert not output.out and 'expected object' in output.err
