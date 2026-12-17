from controller.media_owner_trace import Binding, MediaOwnerTrace


def test_encoder_destination_and_feedback_invalidation_preserve_playback_owner():
    trace = MediaOwnerTrace(
        owner_id="playback-owner", encoder_id="nvenc-0", destination_id="sink-a",
    )

    encoder_delta, accepted = trace.enqueue("transcode", "1080p")
    assert accepted.accepted == (1,)
    assert encoder_delta is not None
    encoder_loss = trace.remove_encoder(fallback_id="software-encoder")
    assert encoder_loss.cancelled == (1,)
    rebound = trace.bind_owner_feedback(
        owner_id="playback-owner", owner_generation=1,
        encoder_id="software-encoder", encoder_generation=2,
        destination_id="sink-a", destination_generation=1,
    )
    assert rebound.feedback_bound

    destination_delta, accepted = trace.enqueue("route_audio", "sink-a")
    assert accepted.accepted == (2,)
    assert destination_delta is not None
    destination_change = trace.change_destination("sink-b")
    assert destination_change.cancelled == (2,)
    rebound = trace.bind_owner_feedback(
        owner_id="playback-owner", owner_generation=1,
        encoder_id="software-encoder", encoder_generation=2,
        destination_id="sink-b", destination_generation=2,
    )
    assert rebound.feedback_bound

    feedback_delta, accepted = trace.enqueue("pause", True)
    assert accepted.accepted == (3,)
    assert feedback_delta is not None
    feedback_loss = trace.withdraw_feedback()
    assert feedback_loss.cancelled == (3,)

    assert trace.state.owner.identity == "playback-owner"
    assert trace.state.owner.generation == 1
    assert trace.state.encoder.identity == "software-encoder"
    assert trace.state.encoder.generation == 2
    assert trace.state.destination.identity == "sink-b"
    assert trace.state.destination.generation == 2
    assert trace.state.confirmed_state == "unknown"
    assert trace.state.confirmed_encoder == Binding("nvenc-0", 1)
    assert trace.state.confirmed_destination.identity == "sink-a"
    assert trace.state.effect_count == 0
    assert trace.state.cancelled == (1, 2, 3)
    assert trace.state.pending == ()

    refused_delta, refusal = trace.enqueue("seek", 30_000)
    assert refused_delta is None
    assert refusal.refused == "required_owner_feedback_unavailable"
    assert trace.state.effect_count == 0


def test_owner_receipt_from_old_encoder_generation_is_refused_without_effect():
    trace = MediaOwnerTrace(
        owner_id="playback-owner", encoder_id="nvenc-0", destination_id="sink-a",
    )
    delta, accepted = trace.enqueue("transcode", "1080p")
    assert accepted.accepted == (1,)
    assert delta is not None

    trace.remove_encoder(fallback_id="software-encoder")
    receipt = trace.owner_receipt(
        delta, owner_id="playback-owner", owner_generation=1,
        encoder_id="nvenc-0", encoder_generation=1,
        destination_id="sink-a", destination_generation=1,
        confirmed_state="playing",
    )

    assert receipt.refused == "stale_or_unbound_owner_receipt"
    assert not receipt.confirmed
    assert trace.state.confirmed_encoder == Binding("nvenc-0", 1)
    assert trace.state.effect_count == 0


def test_receipt_with_wrong_owner_or_destination_cannot_confirm_delta():
    for receipt_fields in (
        {"owner_id": "replacement-owner", "owner_generation": 1,
         "encoder_id": "nvenc-0", "encoder_generation": 1,
         "destination_id": "sink-a", "destination_generation": 1},
        {"owner_id": "playback-owner", "owner_generation": 1,
         "encoder_id": "nvenc-0", "encoder_generation": 1,
         "destination_id": "sink-b", "destination_generation": 2},
    ):
        trace = MediaOwnerTrace(
            owner_id="playback-owner", encoder_id="nvenc-0", destination_id="sink-a",
        )
        delta, accepted = trace.enqueue("pause", True)
        assert accepted.accepted == (1,)
        assert delta is not None
        receipt = trace.owner_receipt(
            delta, **receipt_fields, confirmed_state="paused",
        )
        assert receipt.refused == "stale_or_unbound_owner_receipt"
        assert not receipt.confirmed
        assert trace.state.confirmed_state == "playing"
        assert trace.state.effect_count == 0
