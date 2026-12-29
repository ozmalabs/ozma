# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
import asyncio

import pytest

from focus_history import MAX_TRANSITIONS
from state import AppState, NodeInfo


@pytest.fixture
async def state(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    app = AppState(tmp_path / "tokens.json")
    for name in "abcd":
        await app.add_node(NodeInfo(name, "localhost", 7331, "compute", "test", "1", 1,
                                    api_token="private-token", owner_id="alice"))
    return app


def recent(state, user="alice", visible=frozenset("abcd")):
    return state.focus_history.recent(user_id=user, visible_node_ids=visible,
                                      active_node_id=state.active_node_id)


async def switch(state, names, user="alice"):
    for name in names:
        await state.set_active_node(name, user_id=user)


async def test_completed_distinct_changes_only(state):
    await switch(state, "aa")
    assert recent(state) == []
    await switch(state, "bb")
    with pytest.raises(KeyError):
        await switch(state, "x")
    row, = recent(state)
    assert row == {"evidence": "controller.active_node_changed", "from_node_id": "a",
                   "to_node_id": "b", "timestamp": row["timestamp"]}
    assert row["timestamp"] > 0
    row.clear()
    assert recent(state)[0]["from_node_id"] == "a"
    assert "focus_history" not in state.snapshot()


async def test_scope_and_contiguous_tail(state):
    await switch(state, "abcd")
    for user in (None, "", "bob", " alice"):
        assert recent(state, user) == []
    for visible in (None, "abcd", set(), {"a", "b", "d"}, {"a", "b", "c"}):
        assert recent(state, visible=visible) == []
    assert [r["from_node_id"] for r in recent(state, visible=set("acd"))] == ["c"]
    assert [r["from_node_id"] for r in recent(state)] == ["c", "b", "a"]
    assert not state.focus_history.recent(user_id="alice", visible_node_ids=set("abcd"),
                                          active_node_id="b")


@pytest.mark.parametrize("other", [None, "bob", " ", "a" * 256])
async def test_no_inherited_focus(state, other):
    await switch(state, "ab")
    await switch(state, "c", other)
    assert recent(state, other) == recent(state) == []
    await switch(state, "d")
    assert recent(state) == []


async def test_offline_and_reuse(state):
    await switch(state, "abcd")
    old = state.nodes["b"]
    await state.remove_node("b")
    await state.add_node(old)
    assert [r["from_node_id"] for r in recent(state)] == ["c"]
    await state.remove_node("d")
    await switch(state, "a")
    assert recent(state) == []


async def test_bounded(state):
    await switch(state, "ab" * MAX_TRANSITIONS)
    assert len(recent(state)) == MAX_TRANSITIONS
    assert recent(state)[0]["to_node_id"] == "b"


@pytest.mark.parametrize("failure", [RuntimeError, asyncio.CancelledError])
async def test_interrupted_switch_breaks_chain(state, monkeypatch, failure):
    await switch(state, "ab")

    def fail(record):
        raise failure()

    with monkeypatch.context() as patch:
        patch.setattr(state.monitoring_journal, "append", fail)
        with pytest.raises(failure):
            await switch(state, "c")
    await switch(state, "d")
    assert recent(state) == []
