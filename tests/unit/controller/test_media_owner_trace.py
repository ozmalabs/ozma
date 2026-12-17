from controller.media_owner_trace import MediaOwnerTrace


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
    assert trace.state.confirmed_state == "playing"
    assert trace.state.effect_count == 0
    assert trace.owner_receipt(
        delta, owner_id="playback-owner", owner_generation=1,
        encoder_id="nvenc-0", encoder_generation=1,
        destination_id="sink-a", destination_generation=1,
        confirmed_state="paused",
    ).refused == "stale_or_unbound_owner_receipt"
    assert trace.state.effect_count == 0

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
