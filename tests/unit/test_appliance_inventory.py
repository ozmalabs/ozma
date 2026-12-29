# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
import json
from pathlib import Path

import pytest

from appliance_inventory import ApplianceInventory, MODES


pytestmark = pytest.mark.unit
PROFILES = json.loads((Path(__file__).parents[1] / 'fixtures/appliances/inventory/profiles.json').read_text())


@pytest.fixture
def inventory():
    inv = ApplianceInventory()
    for key, profile in PROFILES.items():
        assert inv.replay_fixture(key, 1, profile, now=100)
    return inv


def rows(inv, key='vidaa', now=101, mode='foreground'):
    devices = [d for d in inv.project(now=now, mode=mode) if d.id == key]
    assert len(devices) == 1
    return {r['provider']: r for r in devices[0].properties['appliance_operations']}


def refresh(inv, generation=1, at=102, level='fixture'):
    return inv.observe('vidaa', generation, 'keys', observed_at=at, level=level,
                       source='d-pad', max_age_seconds=15,
                       availability=dict.fromkeys(MODES, 'available'))


def test_compound_devices_and_evidence(inventory):
    assert len(inventory.project(now=101, mode='foreground')) == 3
    for key, profile in PROFILES.items():
        projected = rows(inventory, key)
        assert len(projected) == len(profile['providers'])
        for entry in profile['providers']:
            row = projected[entry['provider']]
            for field in ('model', 'firmware', 'adapter_revision'):
                assert row[field] == profile[field]
            for field in ('operation', 'source', 'permission'):
                assert row[field] == entry[field]
            assert row['availability'] == dict(zip(MODES, entry['modes']))
            assert row['age_seconds'] == 1 and row['level'] == 'fixture'
    assert set(rows(inventory, 'satellite')) == {'speaker', 'mic'}
    assert rows(inventory, 'touch')['touch']['eligible']
    assert not rows(inventory, 'satellite')['mic']['eligible']
    assert {k: v['status'] for k, v in rows(inventory).items()} == {
        'panel': 'available', 'keys': 'available', 'remote-mic': 'denied',
        'array': 'unsupported', 'speakers': 'available', 'native': 'unknown',
        'events': 'unavailable',
    }


def test_lifecycle_and_independent_capture(inventory):
    assert inventory.set_permission('vidaa', 1, 'remote-mic', 'granted', expires_at=120)
    assert rows(inventory)['remote-mic']['eligible']
    assert not rows(inventory)['array']['eligible']
    assert not rows(inventory, 'satellite')['mic']['eligible']
    assert rows(inventory, now=105)['remote-mic']['status'] == 'stale'
    assert rows(inventory, now=105)['keys']['eligible']
    bg = rows(inventory, mode='background')
    assert bg['speakers']['eligible'] and not bg['keys']['eligible']
    assert not any(r['eligible'] for r in rows(inventory, mode='standby').values())


def test_duplicate_discovery_and_stale_observation(inventory):
    assert not inventory.replay_fixture('vidaa', 1, PROFILES['vidaa'], now=114)
    assert not refresh(inventory, at=99)
    for now in (99, 115, 116):
        keys = rows(inventory, now=now)['keys']
        assert keys['status'] == 'stale' and not keys['eligible']
    assert refresh(inventory, at=116)
    assert rows(inventory, now=116)['keys']['eligible']


@pytest.mark.parametrize('change', ['reconnect', 'firmware', 'adapter_revision'])
def test_revision_requires_new_evidence_and_permission(inventory, change):
    profile = dict(PROFILES['vidaa'])
    if change == 'reconnect':
        assert inventory.withdraw('vidaa', 1)
        assert not any(row['eligible'] for row in rows(inventory).values())
        assert not refresh(inventory)
    else:
        profile[change] = 'updated'
    assert inventory.discover('vidaa', 2, profile)
    assert not inventory.withdraw('vidaa', 1)
    assert not refresh(inventory)
    assert not inventory.set_permission('vidaa', 1, 'keys', 'granted', expires_at=200)
    assert rows(inventory)['keys']['status'] == 'unknown'
    assert refresh(inventory, generation=2)
    assert not rows(inventory, now=102)['keys']['eligible']
    assert inventory.set_permission('vidaa', 2, 'keys', 'granted', expires_at=110)
    keys = rows(inventory, now=102)['keys']
    assert keys['eligible'] and keys['firmware'] == profile['firmware']
    assert keys['adapter_revision'] == profile['adapter_revision']
    assert not rows(inventory, now=102)['panel']['eligible']


def test_conflicting_firmware_with_old_generation_fails_closed(inventory):
    changed = dict(PROFILES['vidaa'], firmware='updated')
    assert not inventory.discover('vidaa', 1, changed)
    assert not rows(inventory)['keys']['eligible']
    assert not inventory.discover('vidaa', 1, PROFILES['vidaa'])
    assert not refresh(inventory)
    assert inventory.replay_fixture('vidaa', 2, changed, now=102)
    assert rows(inventory, now=102)['keys']['eligible']


def test_removal_rejects_late_events(inventory):
    assert inventory.withdraw('vidaa', 1, remove=True)
    assert not inventory.discover('vidaa', 1, PROFILES['vidaa'])
    assert not refresh(inventory)
    assert {d.id for d in inventory.project(now=102, mode='foreground')} == {'touch', 'satellite'}
    assert rows(inventory, 'touch')['panel']['eligible']
    assert inventory.discover('vidaa', 2, PROFILES['vidaa'])
    assert not rows(inventory)['keys']['eligible']


def test_revocation_and_deadline(inventory):
    assert inventory.set_permission('vidaa', 1, 'keys', 'denied')
    assert refresh(inventory)
    assert not inventory.replay_fixture('vidaa', 1, PROFILES['vidaa'], now=103)
    assert rows(inventory, now=103)['keys']['status'] == 'denied'
    assert rows(inventory, now=103)['panel']['eligible']
    assert inventory.set_permission('vidaa', 1, 'keys', 'granted', expires_at=104)
    assert rows(inventory, now=103)['keys']['eligible']
    keys = rows(inventory, now=104)['keys']
    assert keys['permission'] == 'expired' and not keys['eligible']


def test_draft_invalid_time_and_snapshot_isolation(inventory):
    assert refresh(inventory, level='draft')
    assert not rows(inventory, now=102)['keys']['eligible']
    with pytest.raises(ValueError):
        refresh(inventory, at=float('nan'))
    with pytest.raises(ValueError):
        inventory.set_permission('vidaa', 1, 'keys', 'granted', expires_at=float('inf'))
    rows(inventory)['array']['availability']['foreground'] = 'available'
    assert rows(inventory)['array']['status'] == 'unsupported'


def test_trace_excludes_local_and_untrusted_metadata():
    inv = ApplianceInventory()
    entry = dict(PROFILES['vidaa']['providers'][0], provider='private-address',
                 source='private-account', artwork='private-image')
    profile = dict(PROFILES['vidaa'], model='private-model', firmware='private-version',
                   adapter_revision='private-id', providers=[entry], account='private-user')
    inv.replay_fixture('private-device', 1, profile, now=100)
    trace = inv.trace(now=102, mode='foreground')
    assert trace[0][0]['eligible'] and trace[0][0]['age_seconds'] == 2
    assert 'private' not in json.dumps(trace)
