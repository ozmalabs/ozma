"""Regression checks for read-only K-media inventory comparisons."""

from copy import deepcopy
import json

import pytest

from scripts import review_media_inventory as review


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
    with pytest.raises(FileNotFoundError):
        review.verify_variant(tmp_path, report, label)
    path.parent.mkdir(parents=True)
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
