import json
from dataclasses import replace
from pathlib import Path

import pytest

from controller.media_owner_trace import MediaOwnerTrace


@pytest.mark.parametrize(
    "case",
    json.loads(
        (Path(__file__).resolve().parents[3] / "docs" / "media-migration"
         / "i5-readiness-vectors.json").read_text()
    )["cases"],
    ids=lambda case: case["id"],
)
def test_i5_readiness_vector_matches_python_reference(case):
    initial = case["initial"]
    trace = MediaOwnerTrace(
        owner_id=initial["owner"][0],
        encoder_id=initial["encoder"][0],
        destination_id=initial["destination"][0],
    )
    deltas = {}

    for step in case["steps"]:
        op = step["op"]
        expected = step["expected"]
        before = trace.state
        if op == "enqueue":
            delta, result = trace.enqueue(step["operation"], step["value"])
            if delta is not None:
                deltas[delta.delta_id] = delta
        elif op == "replace_owner":
            result = trace.replace_owner(step["owner"])
        elif op == "bind_feedback":
            owner = step["owner"]
            encoder = step["encoder"]
            destination = step["destination"]
            result = trace.bind_owner_feedback(
                owner_id=owner[0], owner_generation=owner[1],
                encoder_id=encoder[0], encoder_generation=encoder[1],
                destination_id=destination[0], destination_generation=destination[1],
            )
        elif op == "remove_encoder":
            result = trace.remove_encoder(fallback_id=step.get("fallback"))
        elif op == "change_destination":
            result = trace.change_destination(step["destination"])
        elif op == "withdraw_feedback":
            result = trace.withdraw_feedback()
        elif op == "receipt":
            delta = deltas[step["delta"]]
            owner = step.get("owner")
            if owner is None:
                owner = [trace.state.owner.identity, trace.state.owner.generation]
            encoder = step.get("encoder")
            if encoder is None:
                bound_encoder = trace.state.encoder
                encoder = (
                    [bound_encoder.identity, bound_encoder.generation]
                    if bound_encoder is not None
                    else [delta.encoder_id, delta.encoder_generation]
                )
            destination = step.get("destination")
            if destination is None:
                destination = [
                    trace.state.destination.identity,
                    trace.state.destination.generation,
                ]
            owner_id, owner_generation = owner
            encoder_id, encoder_generation = encoder
            destination_id, destination_generation = destination
            result = trace.owner_receipt(
                delta, owner_id=owner_id, owner_generation=owner_generation,
                encoder_id=encoder_id, encoder_generation=encoder_generation,
                destination_id=destination_id,
                destination_generation=destination_generation,
                confirmed_state=step.get("confirmed_state", "paused"),
            )
        else:
            pytest.fail(f"unsupported I5 readiness operation: {op}")

        assert result.accepted == tuple(expected.get("accepted", ()))
        assert result.cancelled == tuple(expected.get("cancelled", ()))
        assert result.refused == expected.get("refused")
        if op == "receipt":
            assert result.confirmed == ("refused" not in expected)
            if result.confirmed:
                assert result.owner_receipt == owner_id
        if op == "bind_feedback":
            assert result.feedback_bound == ("refused" not in expected)
        if "confirmed" in expected:
            assert trace.state.confirmed_state == expected["confirmed"]
        if "owner" in expected:
            assert [trace.state.owner.identity, trace.state.owner.generation] == expected["owner"]
        if "playing" in expected:
            assert trace.state.playing is expected["playing"]
        if "feedback_available" in expected:
            assert trace.state.feedback_available is expected["feedback_available"]
        if "feedback_bound" in expected:
            assert [
                [binding.identity, binding.generation]
                for binding in trace.state.feedback_binding
            ] == expected["feedback_bound"]
        if "encoder" in expected:
            if expected["encoder"] is None:
                assert trace.state.encoder is None
            else:
                assert [trace.state.encoder.identity,
                        trace.state.encoder.generation] == expected["encoder"]
        if "destination" in expected:
            assert [trace.state.destination.identity,
                    trace.state.destination.generation] == expected["destination"]
        if "pending" in expected:
            assert [delta.delta_id for delta in trace.state.pending] == expected["pending"]
        if result.refused is not None:
            assert trace.state == before
        if result.cancelled:
            assert trace.state.cancelled[-len(result.cancelled):] == result.cancelled
        if result.accepted:
            assert trace.state.pending[:-1] == before.pending
            assert trace.state.pending[-1].delta_id == result.accepted[-1]
        if result.confirmed:
            assert trace.state.effect_count == before.effect_count + 1
            assert all(delta.delta_id != step["delta"] for delta in trace.state.pending)
            assert trace.state.confirmed_encoder == trace.state.encoder
            assert trace.state.confirmed_destination == trace.state.destination
        else:
            assert trace.state.effect_count == before.effect_count
        assert trace.state.effect_count == expected.get("effects", trace.state.effect_count)


def test_encoder_removal_cancels_delta_and_fallback_needs_bound_owner_receipt():
    trace = MediaOwnerTrace(owner_id="playback-owner", encoder_id="nvenc-0", destination_id="sink-a")
    delta, queued = trace.enqueue("pause", True)
    assert queued.accepted == (1,)
    assert delta is not None

    removed = trace.remove_encoder(fallback_id="software-encoder")
    assert removed.cancelled == (1,)
    assert trace.state.owner.identity == "playback-owner"
    assert trace.state.encoder.identity == "software-encoder"
    assert trace.state.encoder.generation == 2
    assert trace.state.confirmed_state == "unknown"
    assert trace.state.playing is None
    assert trace.state.effect_count == 0
    assert trace.owner_receipt(
        delta, owner_id="playback-owner", owner_generation=1,
        encoder_id="nvenc-0", encoder_generation=1,
        destination_id="sink-a", destination_generation=1,
        confirmed_state="paused",
    ).refused == "stale_or_unbound_owner_receipt"
    assert trace.state.effect_count == 0
    rebound = trace.bind_owner_feedback(
        owner_id="playback-owner", owner_generation=1,
        encoder_id="software-encoder", encoder_generation=2,
        destination_id="sink-a", destination_generation=1,
    )
    assert rebound.feedback_bound
    fallback_delta, queued = trace.enqueue("pause", True)
    assert queued.accepted == (2,)
    assert fallback_delta is not None
    confirmed = trace.owner_receipt(
        fallback_delta, owner_id="playback-owner", owner_generation=1,
        encoder_id="software-encoder", encoder_generation=2,
        destination_id="sink-a", destination_generation=1,
        confirmed_state="paused",
    )
    assert confirmed.confirmed
    assert trace.state.effect_count == 1


def test_destination_change_cancels_old_route_without_retargeting_owner():
    trace = MediaOwnerTrace(owner_id="jellyfin-session-9", encoder_id="encoder-a", destination_id="sink-a")
    delta, _ = trace.enqueue("route_audio", "sink-a")
    assert delta is not None

    changed = trace.change_destination("sink-b")
    assert changed.cancelled == (1,)
    assert (trace.state.owner.identity, trace.state.owner.generation) == ("jellyfin-session-9", 1)
    assert trace.state.destination.identity == "sink-b"
    assert trace.state.destination.generation == 2
    assert trace.state.pending == ()
    assert trace.state.confirmed_state == "unknown"
    assert trace.state.playing is None
    assert trace.owner_receipt(
        delta, owner_id="jellyfin-session-9", owner_generation=1,
        encoder_id="encoder-a", encoder_generation=1,
        destination_id="sink-a", destination_generation=1,
        confirmed_state="playing",
    ).refused == "stale_or_unbound_owner_receipt"
    assert trace.owner_receipt(
        delta, owner_id="jellyfin-session-9", owner_generation=1,
        encoder_id="encoder-a", encoder_generation=1,
        destination_id="sink-b", destination_generation=2,
        confirmed_state="paused",
    ).refused == "stale_or_unbound_owner_receipt"
    assert trace.state.effect_count == 0


def test_mutated_receipt_cannot_consume_a_pending_delta():
    trace = MediaOwnerTrace(owner_id="owner-1", encoder_id="encoder-1", destination_id="sink-1")
    delta, queued = trace.enqueue("pause", True)
    assert queued.accepted == (1,)
    assert delta is not None

    altered = replace(delta, operation="seek", value=12000)
    refused = trace.owner_receipt(
        altered, owner_id="owner-1", owner_generation=1,
        encoder_id="encoder-1", encoder_generation=1,
        destination_id="sink-1", destination_generation=1,
        confirmed_state="paused",
    )
    assert refused.refused == "stale_or_unbound_owner_receipt"
    assert trace.state.pending == (delta,)
    assert trace.state.confirmed_state == "playing"
    assert trace.state.effect_count == 0

    accepted = trace.owner_receipt(
        delta, owner_id="owner-1", owner_generation=1,
        encoder_id="encoder-1", encoder_generation=1,
        destination_id="sink-1", destination_generation=1,
        confirmed_state="paused",
    )
    assert accepted.confirmed
    assert trace.state.pending == ()
    assert trace.state.confirmed_state == "paused"
    assert trace.state.effect_count == 1


def test_feedback_withdrawal_cancels_inflight_deltas_and_refuses_new_controls():
    trace = MediaOwnerTrace(owner_id="player-1", encoder_id="encoder-1", destination_id="sink-1")
    delta, _ = trace.enqueue("seek", 12000)
    assert delta is not None

    withdrawn = trace.withdraw_feedback()
    assert withdrawn.cancelled == (1,)
    refused, refusal = trace.enqueue("pause", True)
    assert refused is None
    assert refusal.refused == "required_owner_feedback_unavailable"
    assert trace.state.pending == ()
    assert trace.state.confirmed_state == "playing"
    assert trace.state.playing is True
    assert trace.state.effect_count == 0


def test_only_current_full_binding_owner_receipt_confirms_state():
    trace = MediaOwnerTrace(owner_id="owner-1", encoder_id="encoder-1", destination_id="sink-1")
    delta, _ = trace.enqueue("pause", True)
    assert delta is not None
    assert trace.owner_receipt(
        delta, owner_id="different-owner", owner_generation=1,
        encoder_id="encoder-1", encoder_generation=1,
        destination_id="sink-1", destination_generation=1,
        confirmed_state="paused",
    ).refused == "stale_or_unbound_owner_receipt"
    assert trace.state.confirmed_state == "playing"
    assert trace.state.effect_count == 0

    confirmed = trace.owner_receipt(
        delta, owner_id="owner-1", owner_generation=1,
        encoder_id="encoder-1", encoder_generation=1,
        destination_id="sink-1", destination_generation=1,
        confirmed_state="paused",
    )
    assert confirmed.confirmed
    assert confirmed.owner_receipt == "owner-1"
    assert trace.state.confirmed_state == "paused"
    assert trace.state.confirmed_encoder.identity == "encoder-1"
    assert trace.state.confirmed_destination.identity == "sink-1"
    assert trace.state.effect_count == 1
    assert trace.owner_receipt(
        delta, owner_id="owner-1", owner_generation=1,
        encoder_id="encoder-1", encoder_generation=1,
        destination_id="sink-1", destination_generation=1,
        confirmed_state="paused",
    ).refused == "stale_or_unbound_owner_receipt"
    assert trace.state.effect_count == 1
