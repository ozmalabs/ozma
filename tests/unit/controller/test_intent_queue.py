from dataclasses import replace
from uuid import uuid4

import pytest

from controller.intent_queue import (
    ApprovedRead,
    Binding,
    IntentReads,
    ReadPlan,
    ReadProvider,
)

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


@pytest.fixture
def graph(tmp_path):
    now = [100]
    log, evidence, records, providers = [], set(), {}, {}

    def add(resource, *deps):
        step = uuid4()
        binding = Binding("tenant", "alice", "inspect", resource, "1")
        records[step] = ApprovedRead(step, binding, 1000, deps)
        providers[binding] = ReadProvider(uuid4(), lambda r: log.append(r.step))
        return step

    root = add("inventory")
    left = add("first", root)
    right = add("second", root)
    goal = add("comparison", left, right)

    def build():
        queue = sdk.OzmaQueue(str(tmp_path / "graph.sqlite"), clock=lambda: now[0])
        return ReadPlan(
            queue,
            goal,
            tuple(records.values()),
            providers,
            lookup=records.get,
            authorized=lambda r: True,
            observed=evidence.__contains__,
        )

    return build, records, providers, log, evidence, now, (root, left, right, goal)


def test_join_needs_fresh_transitive_evidence_even_after_restart(graph):
    build, _, _, log, evidence, _, (root, left, right, goal) = graph
    plan = build()
    assert plan.submit_ready() == (root,)
    assert plan.submit_ready() == (root,)

    def run(step):
        route = plan.route(step)
        assert route.admit() == step.hex
        assert route.execute(step) == {"outcome": "read-returned"}

    run(root)
    assert plan.submit_ready() == ()
    assert not plan.complete()
    assert plan.route(root).admit() is None
    assert plan.route(left).admit() is None
    evidence.add(root)
    assert set(plan.submit_ready()) == {left, right}
    plan = build()
    run(right)
    evidence.add(right)
    assert plan.submit_ready() == (left,)
    assert plan.route(goal).admit() is None
    run(left)
    evidence.add(left)
    assert plan.submit_ready() == (goal,)
    assert plan.route(goal).admit() == goal.hex
    evidence.remove(root)
    assert plan.route(goal).execute(goal) is None
    evidence.add(root)
    assert plan.route(goal).execute(goal) == {"outcome": "read-returned"}
    evidence.add(goal)
    assert plan.submit_ready() == ()
    assert plan.complete()
    evidence.remove(root)
    assert not plan.complete()
    assert plan.submit_ready() == ()
    assert log == [root, right, left, goal]


def test_atomic_frontier_and_changed_approval(graph):
    build, records, _, log, evidence, _, (root, left, right, goal) = graph
    plan = build()
    evidence.add(root)
    route = plan.route(right)
    route.queue.configure(route.channel, max_bytes=1)
    with pytest.raises(ValueError, match="capacity"):
        plan.submit_ready()
    assert plan.route(left).admit() is None
    route.queue.configure(route.channel, max_bytes=1024)
    plan.submit_ready()
    assert route.admit() == right.hex
    records[goal] = replace(records[goal], prerequisites=(right,))
    assert route.execute(right) is None
    with pytest.raises(PermissionError):
        plan.submit_ready()
    assert not log


@pytest.mark.parametrize(
    "case", ["cycle", "missing", "unrelated", "owner", "provider", "expired"]
)
def test_invalid_plan_rejected_before_dispatch(graph, case):
    build, records, providers, log, _, now, (root, left, right, goal) = graph
    if case == "cycle":
        records[root] = replace(records[root], prerequisites=(goal,))
    elif case == "missing":
        del records[left]
    elif case == "unrelated":
        records[goal] = replace(records[goal], prerequisites=(right,))
    elif case == "owner":
        binding = replace(records[left].binding, principal="bob")
        providers[binding] = providers[records[left].binding]
        records[left] = replace(records[left], binding=binding)
    elif case == "provider":
        del providers[records[right].binding]
    else:
        now[0] = 1000
    with pytest.raises((PermissionError, ValueError)):
        build()
    assert not log
