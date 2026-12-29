import socket
from dataclasses import replace

import pytest

from controller import appliance_inference as ai
from scripts.benchmark_appliance_inference import corpus


REQUEST = ai.Request()
CPU = ai.Offer('cpu', 'model', REQUEST, 'local', 10)
ALLOW = ai.Policy(input_granted=True)
FRAME = next(corpus())[1]


@pytest.fixture(autouse=True)
def offline(monkeypatch):
    attempts = []

    def forbid(*args, **kwargs):
        attempts.append(True)
        raise AssertionError('unexpected egress')

    for name in ('socket', 'create_connection', 'getaddrinfo'):
        monkeypatch.setattr(socket, name, forbid)
    yield
    assert not attempts


def test_labels_and_independent_effects():
    slot = ai.Slot(CPU, lambda: 0)
    lease = slot.acquire(REQUEST, ALLOW, 5)
    for label, frame in corpus():
        assert slot.observe(lease, frame, ALLOW) is label
    assert not ALLOW.permits_effect('notify')
    assert not ALLOW.permits_effect('act')
    notify = replace(ALLOW, notify=True)
    assert notify.permits_effect('notify') and not notify.permits_effect('act')
    assert replace(ALLOW, act=True).permits_effect('act')


@pytest.mark.parametrize('change', [dict(operation='transcribe'), dict(input_format='opus'),
                                    dict(model=('goertzel-1000hz', '2')), dict(model=None)])
def test_incompatible(change):
    with pytest.raises(ValueError, match='incompatible'):
        ai.Slot(CPU, lambda: 0).acquire(replace(REQUEST, **change), ALLOW, 1)


@pytest.mark.parametrize('kind', ['fixed-event', 'model', 'general-compute'])
def test_inaccessible_appliance(kind):
    request = REQUEST if kind == 'model' else replace(REQUEST, model=None)
    appliance = ai.Offer('simulated', kind, request, 'local', 10, available=False)
    with pytest.raises(RuntimeError, match='unavailable'):
        ai.Slot(appliance, lambda: 0).acquire(request, ALLOW, 1)
    with pytest.raises(RuntimeError, match='adapter'):
        ai.Slot(replace(appliance, available=True), lambda: 0).acquire(request, ALLOW, 1)


def test_remote_requires_both_policy_and_grant():
    slot = ai.Slot(replace(CPU, locality='remote'), lambda: 0)
    for policy in [ALLOW, replace(ALLOW, remote_granted=True), replace(ALLOW, local_only=False)]:
        with pytest.raises(PermissionError, match='remote denied'):
            slot.acquire(REQUEST, policy, 1)
    with pytest.raises(RuntimeError, match='adapter'):
        slot.acquire(REQUEST, replace(ALLOW, local_only=False, remote_granted=True), 1)


def test_contention_expiry_stop_restart():
    now = 0
    slot = ai.Slot(CPU, lambda: now)
    first = slot.acquire(REQUEST, ALLOW, 1)
    with pytest.raises(RuntimeError, match='overloaded'):
        slot.acquire(REQUEST, ALLOW, 1)
    now = 1
    with pytest.raises(RuntimeError, match='expired'):
        slot.observe(first, FRAME, ALLOW)
    second = slot.acquire(REQUEST, ALLOW, 1)
    slot.stop(second)
    third = slot.acquire(REQUEST, ALLOW, 1)
    slot.stop(second)
    assert slot.observe(third, FRAME, ALLOW)
    slot.restart()
    current = slot.acquire(REQUEST, ALLOW, 100)
    assert current.expires == CPU.expires
    for stale in (second, third, replace(current)):
        with pytest.raises(RuntimeError, match='invalid'):
            slot.observe(stale, FRAME, ALLOW)
    now = CPU.expires
    with pytest.raises(RuntimeError, match='unavailable'):
        slot.acquire(REQUEST, ALLOW, 1)


def test_revocation_and_failure_release_without_fallback(monkeypatch):
    slot = ai.Slot(CPU, lambda: 0)
    with pytest.raises(PermissionError):
        slot.acquire(REQUEST, ai.Policy(), 1)
    lease = slot.acquire(REQUEST, ALLOW, 1)
    with pytest.raises(PermissionError):
        slot.observe(lease, FRAME, ai.Policy())
    lease = slot.acquire(REQUEST, ALLOW, 1)
    with pytest.raises(ValueError):
        slot.observe(lease, b'', ALLOW)

    def fail(frame):
        raise OSError('offline')

    monkeypatch.setattr(ai, 'detect', fail)
    lease = slot.acquire(REQUEST, ALLOW, 1)
    with pytest.raises(OSError, match='offline'):
        slot.observe(lease, FRAME, ALLOW)
    slot.stop(slot.acquire(REQUEST, ALLOW, 1))
