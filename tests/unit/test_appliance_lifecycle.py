# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
import json
from dataclasses import replace
from pathlib import Path

import pytest

from appliance_inventory import ApplianceInventory, MODES
from appliance_lifecycle import ApplianceLifecycle
from appliance_playback import Route, evaluate

pytestmark = pytest.mark.unit
PROFILES = json.loads((Path(__file__).parents[1] / 'fixtures/appliances/inventory/profiles.json').read_text())
TV = PROFILES['vidaa']
KEYS = ('vidaa', 1, 'keys', 'input')
FG = dict(now=101, mode='foreground')


@pytest.fixture
def lifecycle():
    inv = ApplianceInventory()
    assert inv.replay_fixture('vidaa', 1, TV, now=100)
    return ApplianceLifecycle(inv)


def test_standalone_tv_app_return_sleep_and_expiry(lifecycle):
    check = lifecycle.revalidate
    foreground = {'panel', 'keys', 'speakers'}
    for now, mode, expected in [(101, 'foreground', foreground), (102, 'background', {'speakers'}),
                                (103, 'foreground', foreground), (104, 'standby', set()),
                                (105, 'foreground', foreground)]:
        assert {p['provider'] for p in TV['providers'] if check(
            'vidaa', 1, p['provider'], p['operation'], now=now, mode=mode)} == expected
    assert not check('vidaa', 1, 'keys', 'capture', now=105, mode='foreground')
    assert not check(*KEYS, now=115, mode='foreground')
    assert check('vidaa', 1, 'panel', 'display', now=115, mode='foreground')


def test_network_loss_and_revocation_are_local(lifecycle):
    inv, check = lifecycle.inventory, lifecycle.revalidate
    for key in ('touch', 'satellite'):
        assert inv.replay_fixture(key, 1, PROFILES[key], now=100)
    assert inv.set_permission('satellite', 1, 'mic', 'granted', expires_at=110)
    assert check('satellite', 1, 'mic', 'capture', **FG)
    assert not check('vidaa', 1, 'remote-mic', 'capture', **FG)
    assert inv.set_permission('vidaa', 1, 'keys', 'denied')
    assert not check(*KEYS, **FG)
    assert check('vidaa', 1, 'panel', 'display', **FG)
    assert inv.withdraw('vidaa', 1)
    assert not check('vidaa', 1, 'panel', 'display', **FG)
    assert check('touch', 1, 'touch', 'input', **FG)
    assert inv.replay_fixture('vidaa', 2, TV, now=102)
    assert not check(*KEYS, now=103, mode='foreground')
    assert check('vidaa', 2, 'keys', 'input', now=103, mode='foreground')


def test_controller_outage_stock_actions_bypass_controller(lifecycle):
    # Independent synthetic stock handler; no hardware or vendor app claims.
    delivered = []

    def press(action, generation, now):
        if action in ('home', 'select-input', 'open-independent-app'):
            delivered.append(('stock', action))
        elif lifecycle.revalidate('vidaa', generation, 'keys', 'input', now=now, mode='foreground'):
            delivered.append(('controller', action))

    lifecycle.controller_lost(now=101)
    press('extend', 1, 101)
    assert lifecycle.inventory.replay_fixture('vidaa', 2, TV, now=102)
    for action in ('home', 'select-input', 'open-independent-app', 'extend'):
        press(action, 2, 103)
    lifecycle.restart(now=104)
    press('extend', 2, 104)
    assert lifecycle.inventory.replay_fixture('vidaa', 3, TV, now=105)
    press('cancel', 3, 105)
    assert delivered == [('stock', 'home'), ('stock', 'select-input'),
                         ('stock', 'open-independent-app'), ('controller', 'cancel')]


def test_restart_cold_boot_update_and_rollback(lifecycle):
    inv, check = lifecycle.inventory, lifecycle.revalidate
    lifecycle.restart(now=101)
    assert not check(*KEYS, **FG)
    keys = next(p for p in TV['providers'] if p['provider'] == 'keys')
    for gen, profile in enumerate((TV, dict(TV, firmware='fixture-2'), TV), 2):
        now = 100 + gen
        assert inv.discover('vidaa', gen, profile)
        binding = ('vidaa', gen, 'keys')
        assert not check(*binding, 'input', now=now, mode='foreground')
        assert inv.observe(*binding, observed_at=now, max_age_seconds=keys['ttl'], source=keys['source'],
                           level='fixture', availability=dict(zip(MODES, keys['modes'])))
        assert not check(*binding, 'input', now=now, mode='foreground')
        assert inv.set_permission(*binding, 'granted', expires_at=120)
        assert check(*binding, 'input', now=now, mode='foreground')
        for old in range(1, gen):
            assert not check('vidaa', old, 'keys', 'input', now=now, mode='foreground')


def test_native_requires_fresh_provider_and_separate_a7_evidence(lifecycle):
    route = Route('synthetic-clip', 'sdr', 'native-media')
    simulated = dict(approved={'direct'}, supported={'sdr'}, receiver_output='sdr',
                     panel=('panel-osd', 'sdr'))
    playback = lifecycle.native_playback
    assert not playback('vidaa', 1, route, **FG, **simulated)
    inv = lifecycle.inventory
    assert inv.observe('vidaa', 1, 'native', observed_at=101, max_age_seconds=5,
                       source='simulation', level='fixture', availability=dict(
                           foreground='available', background='unknown', standby='unavailable'))
    assert inv.set_permission('vidaa', 1, 'native', 'granted', expires_at=110)
    assert playback('vidaa', 1, route, **FG, **simulated)
    assert not playback('vidaa', 1, route, **FG, **dict(simulated, panel=None))
    hdmi = replace(route, receiver='hdmi')
    assert evaluate(hdmi, **simulated) == 'matched-lab'
    for other in (hdmi, replace(route, receiver='browser')):
        assert not playback('vidaa', 1, other, **FG, **simulated)
    assert not playback('vidaa', 1, route, now=106, mode='foreground', **simulated)
