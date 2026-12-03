import threading

import pytest

from controller.network_ir.n4_fake import (
    ApprovalRequired, FakeExecutor, FakeTarget, ManagementPathDependency,
    N4Error, StalePlan,
)


def setup():
    target = FakeTarget("fake:router", {"route": "old"})
    return target, FakeExecutor(enabled=True)


def test_disabled_and_exact_plan_approval_required():
    target = FakeTarget("fake:r", 0)
    plan = FakeExecutor().plan(target, 1)
    with pytest.raises(ApprovalRequired):
        FakeExecutor().apply(target, plan, approved_plan_id=plan.plan_id)
    with pytest.raises(ApprovalRequired):
        FakeExecutor(enabled=True).apply(target, plan, approved_plan_id="other")


def test_stale_plan_rejected():
    target, executor = setup()
    plan = executor.plan(target, {"route": "new"})
    target.state = {"route": "external"}
    with pytest.raises(StalePlan):
        executor.apply(target, plan, approved_plan_id=plan.plan_id)


def test_idempotent_after_completion_and_restart():
    target, executor = setup()
    plan = executor.plan(target, {"route": "new"})
    assert executor.apply(target, plan, approved_plan_id=plan.plan_id) == "completed"
    executor.restart()
    assert executor.apply(target, plan, approved_plan_id=plan.plan_id) == "already-completed"


def test_partial_failure_requires_reconcile_then_new_plan():
    target, executor = setup()
    plan = executor.plan(target, {"route": "new"})
    target.fail_after = 0
    with pytest.raises(N4Error):
        executor.apply(target, plan, approved_plan_id=plan.plan_id)
    assert executor.status(plan) == "partial"
    assert executor.reconcile(target, plan) == "not-applied"
    target.fail_after = None
    fresh = executor.plan(target, {"route": "new"})
    assert executor.apply(target, fresh, approved_plan_id=fresh.plan_id) == "completed"


def test_lost_ack_is_reconciled_and_duplicate_apply_is_safe():
    target, executor = setup()
    plan = executor.plan(target, {"route": "new"})
    target.lose_ack = True
    with pytest.raises(N4Error):
        executor.apply(target, plan, approved_plan_id=plan.plan_id)
    executor.restart()
    assert executor.reconcile(target, plan) == "completed"
    assert executor.apply(target, plan, approved_plan_id=plan.plan_id) == "already-completed"


def test_management_path_dependency_blocks_plan():
    target = FakeTarget("fake:mgmt", 1, management_path="fake:mgmt")
    executor = FakeExecutor(enabled=True)
    plan = executor.plan(target, 0)
    with pytest.raises(ManagementPathDependency):
        executor.apply(target, plan, approved_plan_id=plan.plan_id)


def test_writes_for_same_resource_are_serialized():
    target, executor = setup()
    plans = [executor.plan(target, i) for i in (1, 2)]
    # Hold target lock while first apply executes to deterministically queue second.
    outcomes = []
    def run(plan):
        try:
            outcomes.append(executor.apply(target, plan, approved_plan_id=plan.plan_id))
        except StalePlan:
            outcomes.append("stale")
    first = threading.Thread(target=run, args=(plans[0],))
    second = threading.Thread(target=run, args=(plans[1],))
    target._lock.acquire()
    first.start()
    second.start()
    target._lock.release()
    first.join(); second.join()
    assert sorted(outcomes) == ["completed", "stale"]
