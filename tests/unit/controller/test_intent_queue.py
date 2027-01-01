from dataclasses import replace
from uuid import uuid4

import pytest

from controller.intent_queue import ApprovedRead, Binding, IntentReads

sdk = pytest.importorskip("ozma_sdk.ozmaqueue")


@pytest.fixture
def host(tmp_path):
    now = [1_000_000_000]
    route = uuid4()
    binding = Binding("fixture", "alice", "inventory.read", "office", "1")
    approved = {}
    evidence = set()
    calls = []

    def open_route(**overrides):
        q = sdk.OzmaQueue(str(tmp_path / "queue.sqlite"), clock=lambda: now[0])
        options = {
            "lookup": approved.get,
            "authorized": lambda r: True,
            "observed": evidence.__contains__,
            "read": lambda r: calls.append(r.step),
        }
        return IntentReads(q, route, binding, **(options | overrides))

    def approve(*deps):
        step = uuid4()
        approved[step] = ApprovedRead(step, binding, now[0] + 20_000_000_000, deps)
        return step

    return open_route, approve, approved, evidence, calls, now


def test_restart_and_replay_do_not_repeat_read_or_prove_effect(host):
    open_route, approve, _, evidence, calls, _ = host
    first = approve()
    second = approve(first)
    reads = open_route()
    reads.submit(first)
    reads.submit(first)
    reads = open_route()
    assert reads.admit() == first.hex
    assert reads.admit() is None
    assert reads.execute(first) == {"outcome": "read-returned"}
    assert reads.execute(first) is None
    assert calls == [first]
    assert [r[0] for r in reads.actions.receipts(first.hex)] == [
        "admitted",
        "claimed",
        "running",
        "finished",
    ]
    with pytest.raises(PermissionError):
        reads.submit(second)
    evidence.add(first)
    reads.submit(second)
    reads.admit()
    evidence.clear()
    assert reads.execute(second) is None
    assert calls == [first]


def test_expiry_binding_and_revocation(host):
    open_route, approve, approved, _, calls, now = host
    reads = open_route()
    step = approve()
    original = approved[step]
    approved[step] = replace(
        original, binding=replace(original.binding, principal="bob")
    )
    with pytest.raises(PermissionError):
        reads.submit(step)
    approved[step] = original
    reads.submit(step)
    reads.admit()
    assert open_route(authorized=lambda r: False).execute(step) is None
    now[0] = original.expires_ns
    assert reads.execute(step) is None
    assert calls == []


def test_failed_handler_stays_uncertain(host):
    open_route, approve, _, _, _, _ = host

    def failed(_):
        raise RuntimeError("inconclusive")

    reads = open_route(read=failed)
    step = approve()
    reads.submit(step)
    reads.admit()
    assert reads.execute(step)["classification"] == "uncertain"
    assert reads.execute(step) is None


def test_mismatched_envelope_cannot_substitute_another_approved_step(host):
    open_route, approve, _, _, calls, _ = host
    reads = open_route()
    step, other = approve(), approve()
    body = reads.actions.envelope(
        step.hex, reads.route, other.hex, generation=reads.generation
    )
    reads.queue.enqueue(reads.channel, body, message_id=step.hex)
    reads.admit()
    assert reads.execute(step) == {"outcome": "withheld"}
    assert not calls
