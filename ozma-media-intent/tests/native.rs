// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Native execution of the shared trace and detailed reducer state checks.

use ozma_media_intent::{outcome, Op, Player, Receipt, State};
use std::fs;
use std::path::PathBuf;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn trace_path() -> PathBuf {
    manifest_dir().join("tests/trace.tsv")
}

fn parse_u32(column: &str, line_no: usize) -> u32 {
    column
        .parse()
        .unwrap_or_else(|_| panic!("line {line_no}: expected unsigned integer, got {column:?}"))
}

#[test]
fn native_player_executes_shared_playback_trace() {
    let trace = fs::read_to_string(trace_path()).expect("read tests/trace.tsv");
    let mut player = Player::default();
    let mut steps = 0usize;
    let mut seen_ops = [false; 12];

    for (index, raw) in trace.lines().enumerate() {
        let line_no = index + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let columns: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(columns.len(), 5, "line {line_no}: expected 5 columns");
        let expected_return = columns[3];
        let expected_state = parse_u32(columns[4], line_no);

        match columns[0] {
            "state" => {
                assert_eq!(expected_return, "-", "line {line_no}: state has no return");
                assert_eq!(
                    player.state().as_u32(),
                    expected_state,
                    "line {line_no}: state mismatch"
                );
            }
            "reset" => {
                assert_eq!(expected_return, "-", "line {line_no}: reset has no return");
                player.reset();
                assert_eq!(
                    player.state().as_u32(),
                    expected_state,
                    "line {line_no}: state mismatch after reset"
                );
            }
            action => {
                let op = parse_u32(action, line_no);
                if (1..=11).contains(&op) {
                    seen_ops[op as usize] = true;
                }
                let generation = parse_u32(columns[1], line_no);
                let sequence = parse_u32(columns[2], line_no);
                let expected_return = parse_u32(expected_return, line_no);
                let actual_return = player.dispatch(op, generation, sequence);
                assert_eq!(
                    actual_return, expected_return,
                    "line {line_no}: dispatch return mismatch for op {op}"
                );
                assert_eq!(
                    player.state().as_u32(),
                    expected_state,
                    "line {line_no}: state mismatch after op {op}"
                );
            }
        }
        steps += 1;
    }

    assert!(steps > 50, "trace unexpectedly short: {steps}");
    for (op, seen) in seen_ops.iter().enumerate().skip(1) {
        assert!(seen, "trace does not exercise op {op}");
    }
}

#[test]
fn pending_effect_receipt_and_cancellation_tracking() {
    let mut player = Player::default();
    assert_eq!(player.state(), State::Unknown);
    assert_eq!(player.binding(), None);
    assert_eq!(player.pending(), None);
    assert_eq!(player.receipt(), None);

    assert_eq!(
        player.dispatch(Op::Bind as u32, 1, 99),
        outcome::BINDING_CHANGE
    );
    assert_eq!(player.binding(), Some(1));
    assert_eq!(player.highest_binding(), 1);
    assert_eq!(player.sequence(), 0);
    assert_eq!(player.state(), State::Ready);

    // First effect request is pending; confirmed state stays Ready.
    assert_eq!(
        player.dispatch(Op::RequestPlay as u32, 1, 1),
        outcome::PENDING_ACTION
    );
    assert_eq!(
        player.pending(),
        Some(ozma_media_intent::PendingEffect {
            op: Op::RequestPlay,
            generation: 1,
            sequence: 1,
        })
    );
    assert_eq!(player.receipt(), None);
    assert_eq!(player.state(), State::Ready);
    assert_eq!(player.effect_count(), 1);

    // A later request supersedes and cancels the earlier pending effect.
    assert_eq!(
        player.dispatch(Op::RequestPause as u32, 1, 2),
        outcome::PENDING_ACTION
    );
    assert_eq!(player.pending().map(|p| p.op), Some(Op::RequestPause));
    assert_eq!(player.cancellation_count(), 1);
    assert_eq!(player.effect_count(), 2);

    // Unrelated observed playing confirms state and receipt but does not
    // acknowledge or cancel the pending pause request.
    assert_eq!(
        player.dispatch(Op::ObservedPlaying as u32, 1, 3),
        outcome::OBSERVATION
    );
    assert_eq!(player.state(), State::Playing);
    assert_eq!(player.pending().map(|p| p.op), Some(Op::RequestPause));
    assert_eq!(
        player.receipt(),
        Some(Receipt {
            op: Op::ObservedPlaying,
            generation: 1,
            sequence: 3,
            state: State::Playing,
        })
    );
    assert_eq!(player.observation_count(), 1);
    assert_eq!(player.cancellation_count(), 1);
    assert_eq!(player.effect_count(), 2);

    // Matching observed paused fulfils the pending pause without cancellation.
    assert_eq!(
        player.dispatch(Op::ObservedPaused as u32, 1, 4),
        outcome::OBSERVATION
    );
    assert_eq!(player.state(), State::Paused);
    assert_eq!(player.pending(), None);
    assert_eq!(player.receipt().map(|r| r.op), Some(Op::ObservedPaused));
    assert_eq!(player.observation_count(), 2);
    assert_eq!(player.cancellation_count(), 1);

    // Refused stale input does not replace pending work or advance sequence.
    assert_eq!(
        player.dispatch(Op::RequestSeek as u32, 1, 5),
        outcome::PENDING_ACTION
    );
    assert_eq!(
        player.dispatch(Op::RequestStop as u32, 1, 5),
        outcome::REFUSED
    );
    assert_eq!(
        player.dispatch(Op::RequestStop as u32, 1, 3),
        outcome::REFUSED
    );
    assert_eq!(player.pending().map(|p| p.op), Some(Op::RequestSeek));
    assert_eq!(player.sequence(), 5);
    assert_eq!(player.cancellation_count(), 1);

    // Feedback loss cancels the pending seek, clears receipt, becomes unknown.
    assert_eq!(
        player.dispatch(Op::Unbind as u32, 1, 5),
        outcome::BINDING_CHANGE
    );
    assert_eq!(player.state(), State::Unknown);
    assert_eq!(player.binding(), None);
    assert_eq!(player.pending(), None);
    assert_eq!(player.receipt(), None);
    assert_eq!(player.cancellation_count(), 2);
    assert_eq!(player.effect_count(), 3);
    assert_eq!(player.highest_binding(), 1);

    // Rebinding requires a fresh generation; old generation stays refused.
    assert_eq!(player.dispatch(Op::Bind as u32, 1, 0), outcome::REFUSED);
    assert_eq!(
        player.dispatch(Op::RequestPlay as u32, 1, 6),
        outcome::REFUSED
    );
    assert_eq!(
        player.dispatch(Op::ObservedPlaying as u32, 1, 6),
        outcome::REFUSED
    );
    assert_eq!(
        player.dispatch(Op::Bind as u32, 2, 0),
        outcome::BINDING_CHANGE
    );
    assert_eq!(player.binding(), Some(2));
    assert_eq!(player.state(), State::Ready);
}

#[test]
fn unmatched_observations_leave_pending_request_outstanding() {
    let mut player = Player::default();
    assert_eq!(
        player.dispatch(Op::Bind as u32, 1, 0),
        outcome::BINDING_CHANGE
    );
    assert_eq!(
        player.dispatch(Op::RequestPlay as u32, 1, 1),
        outcome::PENDING_ACTION
    );

    // seeked during pending play is accepted as an observation but does not
    // acknowledge the play request or count as a cancellation.
    assert_eq!(
        player.dispatch(Op::ObservedSeeked as u32, 1, 2),
        outcome::OBSERVATION
    );
    assert_eq!(player.state(), State::Ready);
    assert_eq!(player.receipt().map(|r| r.op), Some(Op::ObservedSeeked));
    assert_eq!(player.pending().map(|p| p.op), Some(Op::RequestPlay));
    assert_eq!(player.pending().map(|p| p.sequence), Some(1));
    assert_eq!(player.cancellation_count(), 0);
    assert_eq!(player.effect_count(), 1);
    assert_eq!(player.observation_count(), 1);

    // A paused observation is also unrelated to pending play.
    assert_eq!(
        player.dispatch(Op::ObservedPaused as u32, 1, 3),
        outcome::OBSERVATION
    );
    assert_eq!(player.state(), State::Paused);
    assert_eq!(player.pending().map(|p| p.op), Some(Op::RequestPlay));
    assert_eq!(player.cancellation_count(), 0);

    // Matching playing feedback finally acknowledges the pending play.
    assert_eq!(
        player.dispatch(Op::ObservedPlaying as u32, 1, 4),
        outcome::OBSERVATION
    );
    assert_eq!(player.state(), State::Playing);
    assert_eq!(player.pending(), None);
    assert_eq!(player.cancellation_count(), 0);
    assert_eq!(player.observation_count(), 3);

    // Pending seek ignores playing until seeked arrives.
    assert_eq!(
        player.dispatch(Op::RequestSeek as u32, 1, 5),
        outcome::PENDING_ACTION
    );
    assert_eq!(
        player.dispatch(Op::ObservedPlaying as u32, 1, 6),
        outcome::OBSERVATION
    );
    assert_eq!(player.pending().map(|p| p.op), Some(Op::RequestSeek));
    assert_eq!(
        player.dispatch(Op::ObservedSeeked as u32, 1, 7),
        outcome::OBSERVATION
    );
    assert_eq!(player.pending(), None);
    assert_eq!(player.state(), State::Playing);
    assert_eq!(player.cancellation_count(), 0);

    // Stop accepts either paused or ended as matching feedback.
    assert_eq!(
        player.dispatch(Op::RequestStop as u32, 1, 8),
        outcome::PENDING_ACTION
    );
    assert_eq!(
        player.dispatch(Op::ObservedPlaying as u32, 1, 9),
        outcome::OBSERVATION
    );
    assert_eq!(player.pending().map(|p| p.op), Some(Op::RequestStop));
    assert_eq!(
        player.dispatch(Op::ObservedPaused as u32, 1, 10),
        outcome::OBSERVATION
    );
    assert_eq!(player.pending(), None);
    assert_eq!(player.cancellation_count(), 0);

    assert_eq!(
        player.dispatch(Op::RequestStop as u32, 1, 11),
        outcome::PENDING_ACTION
    );
    assert_eq!(
        player.dispatch(Op::ObservedEnded as u32, 1, 12),
        outcome::OBSERVATION
    );
    assert_eq!(player.pending(), None);
    assert_eq!(player.state(), State::Ended);
    assert_eq!(player.cancellation_count(), 0);
}

#[test]
fn ended_and_failed_are_terminal_for_the_current_generation() {
    let mut player = Player::default();
    assert_eq!(
        player.dispatch(Op::Bind as u32, 1, 0),
        outcome::BINDING_CHANGE
    );
    assert_eq!(
        player.dispatch(Op::RequestPlay as u32, 1, 1),
        outcome::PENDING_ACTION
    );

    // Terminal ended releases the service and cancels the unmatched play.
    assert_eq!(
        player.dispatch(Op::ObservedEnded as u32, 1, 2),
        outcome::OBSERVATION
    );
    assert_eq!(player.state(), State::Ended);
    assert!(player.is_terminal());
    assert_eq!(player.binding(), Some(1));
    assert_eq!(player.pending(), None);
    assert_eq!(player.cancellation_count(), 1);
    assert_eq!(player.receipt().map(|r| r.op), Some(Op::ObservedEnded));
    assert_eq!(player.sequence(), 2);
    assert_eq!(player.effect_count(), 1);
    assert_eq!(player.observation_count(), 1);

    // No request or observation is accepted after terminal release.
    for (op, sequence) in [
        (Op::RequestPlay, 3),
        (Op::RequestPause, 4),
        (Op::RequestSeek, 5),
        (Op::ObservedPlaying, 6),
        (Op::ObservedPaused, 7),
        (Op::ObservedSeeked, 8),
        (Op::ObservedEnded, 9),
        (Op::ObservedFailed, 10),
    ] {
        assert_eq!(
            player.dispatch(op as u32, 1, sequence),
            outcome::REFUSED,
            "{op:?} should be refused after ended"
        );
    }
    assert_eq!(player.state(), State::Ended);
    assert_eq!(player.sequence(), 2);
    assert_eq!(player.effect_count(), 1);
    assert_eq!(player.observation_count(), 1);
    assert_eq!(player.cancellation_count(), 1);
    assert_eq!(player.receipt().map(|r| r.op), Some(Op::ObservedEnded));

    // Unbind current generation is allowed, but rebind must be newer.
    assert_eq!(player.dispatch(Op::Unbind as u32, 2, 0), outcome::REFUSED);
    assert_eq!(
        player.dispatch(Op::Unbind as u32, 1, 0),
        outcome::BINDING_CHANGE
    );
    assert_eq!(player.state(), State::Unknown);
    assert!(!player.is_terminal());
    assert_eq!(player.binding(), None);
    assert_eq!(player.dispatch(Op::Bind as u32, 1, 0), outcome::REFUSED);
    assert_eq!(
        player.dispatch(Op::Bind as u32, 2, 0),
        outcome::BINDING_CHANGE
    );
    assert_eq!(player.state(), State::Ready);

    // Failed is terminal too, and cancels an unmatched pending request.
    assert_eq!(
        player.dispatch(Op::RequestPause as u32, 2, 1),
        outcome::PENDING_ACTION
    );
    assert_eq!(
        player.dispatch(Op::ObservedFailed as u32, 2, 2),
        outcome::OBSERVATION
    );
    assert_eq!(player.state(), State::Failed);
    assert!(player.is_terminal());
    assert_eq!(player.pending(), None);
    assert_eq!(player.cancellation_count(), 2);
    assert_eq!(
        player.dispatch(Op::RequestPlay as u32, 2, 3),
        outcome::REFUSED
    );
    assert_eq!(
        player.dispatch(Op::ObservedPlaying as u32, 2, 3),
        outcome::REFUSED
    );

    // A newer bind can leave the terminal generation directly.
    assert_eq!(
        player.dispatch(Op::Bind as u32, 3, 0),
        outcome::BINDING_CHANGE
    );
    assert_eq!(player.state(), State::Ready);
    assert!(!player.is_terminal());
    assert_eq!(player.sequence(), 0);

    // A terminal failed release does not match a pending stop and counts a cancellation.
    assert_eq!(
        player.dispatch(Op::RequestStop as u32, 3, 1),
        outcome::PENDING_ACTION
    );
    assert_eq!(
        player.dispatch(Op::ObservedFailed as u32, 3, 2),
        outcome::OBSERVATION
    );
    assert_eq!(player.state(), State::Failed);
    assert_eq!(player.pending(), None);
    assert_eq!(player.cancellation_count(), 3);
    assert_eq!(
        player.dispatch(Op::Unbind as u32, 3, 0),
        outcome::BINDING_CHANGE
    );
    assert_eq!(player.state(), State::Unknown);
}

#[test]
fn refused_binding_changes_preserve_current_owner_and_pending_effect() {
    let mut player = Player::default();
    assert_eq!(
        player.dispatch(Op::Bind as u32, 4, 0),
        outcome::BINDING_CHANGE
    );
    assert_eq!(
        player.dispatch(Op::RequestPlay as u32, 4, 1),
        outcome::PENDING_ACTION
    );
    // Zero, equal and older generations cannot rebind or disturb pending state.
    for generation in [0, 1, 3, 4] {
        assert_eq!(
            player.dispatch(Op::Bind as u32, generation, 0),
            outcome::REFUSED
        );
        assert_eq!(player.binding(), Some(4));
        assert_eq!(player.state(), State::Ready);
        assert_eq!(player.sequence(), 1);
        assert_eq!(player.pending().map(|p| p.op), Some(Op::RequestPlay));
    }
    // Unbind with another generation is also refused.
    assert_eq!(player.dispatch(Op::Unbind as u32, 5, 0), outcome::REFUSED);
    assert_eq!(player.binding(), Some(4));
    // A strictly newer binding cancels pending work and resets sequence.
    assert_eq!(
        player.dispatch(Op::Bind as u32, 5, 0),
        outcome::BINDING_CHANGE
    );
    assert_eq!(player.pending(), None);
    assert_eq!(player.cancellation_count(), 1);
    assert_eq!(player.sequence(), 0);
    assert_eq!(player.state(), State::Ready);
}

#[test]
fn seeked_observation_preserves_confirmed_transport_or_confirms_ready() {
    let mut player = Player::default();
    assert_eq!(
        player.dispatch(Op::Bind as u32, 1, 0),
        outcome::BINDING_CHANGE
    );

    // A seeked observation without playing/paused confirms readiness only.
    assert_eq!(
        player.dispatch(Op::ObservedSeeked as u32, 1, 1),
        outcome::OBSERVATION
    );
    assert_eq!(player.state(), State::Ready);

    assert_eq!(
        player.dispatch(Op::ObservedPlaying as u32, 1, 2),
        outcome::OBSERVATION
    );
    assert_eq!(
        player.dispatch(Op::ObservedSeeked as u32, 1, 3),
        outcome::OBSERVATION
    );
    assert_eq!(player.state(), State::Playing);

    assert_eq!(
        player.dispatch(Op::ObservedPaused as u32, 1, 4),
        outcome::OBSERVATION
    );
    assert_eq!(
        player.dispatch(Op::ObservedSeeked as u32, 1, 5),
        outcome::OBSERVATION
    );
    assert_eq!(player.state(), State::Paused);

    assert_eq!(
        player.dispatch(Op::ObservedEnded as u32, 1, 6),
        outcome::OBSERVATION
    );
    assert_eq!(player.state(), State::Ended);
    // Ended is terminal: seeked is refused and cannot turn it back to Ready.
    assert_eq!(
        player.dispatch(Op::ObservedSeeked as u32, 1, 7),
        outcome::REFUSED
    );
    assert_eq!(player.state(), State::Ended);
    assert_eq!(player.receipt().map(|r| r.op), Some(Op::ObservedEnded));
}

#[test]
fn state_numeric_mapping_and_reset_are_stable() {
    assert_eq!(State::Unknown.as_u32(), 0);
    assert_eq!(State::Ready.as_u32(), 1);
    assert_eq!(State::Playing.as_u32(), 2);
    assert_eq!(State::Paused.as_u32(), 3);
    assert_eq!(State::Ended.as_u32(), 4);
    assert_eq!(State::Failed.as_u32(), 5);
    assert_eq!(u32::from(State::Failed), 5);

    let mut player = Player::default();
    player.dispatch(Op::Bind as u32, 9, 0);
    player.dispatch(Op::RequestPlay as u32, 9, 1);
    player.dispatch(Op::ObservedPlaying as u32, 9, 2);
    assert_eq!(player.effect_count(), 1);
    assert_eq!(player.observation_count(), 1);
    player.reset();
    assert_eq!(player, Player::default());
    assert_eq!(player.highest_binding(), 0);
    assert_eq!(
        player.dispatch(Op::Bind as u32, 1, 0),
        outcome::BINDING_CHANGE
    );
}

#[test]
fn dispatch_by_stable_task_id_uses_compiled_declaration_binding() {
    use ozma_media_intent::{
        declared_request_ops, request_op_for_task, task_binding, task_bindings, REQUEST_OP_PAUSE,
        REQUEST_OP_PLAY, REQUEST_OP_SEEK, REQUEST_OP_STOP, TASK_PAUSE, TASK_PLAY, TASK_SEEK,
        TASK_STOP,
    };

    assert_eq!(TASK_PLAY, "media.play");
    assert_eq!(TASK_PAUSE, "media.pause");
    assert_eq!(TASK_SEEK, "media.seek");
    assert_eq!(TASK_STOP, "media.stop");
    assert_eq!(REQUEST_OP_PLAY, 3);
    assert_eq!(REQUEST_OP_PAUSE, 4);
    assert_eq!(REQUEST_OP_SEEK, 5);
    assert_eq!(REQUEST_OP_STOP, 6);
    assert_eq!(declared_request_ops(), &[3, 4, 5, 6]);
    assert_eq!(task_bindings().len(), 4);
    assert_eq!(request_op_for_task(TASK_PLAY), Some(3));
    assert_eq!(request_op_for_task(TASK_PAUSE), Some(4));
    assert_eq!(request_op_for_task(TASK_SEEK), Some(5));
    assert_eq!(request_op_for_task(TASK_STOP), Some(6));
    for host_task in [
        "media.library",
        "media.browse",
        "media.search",
        "media.details",
        "media.track.select",
        "media.resume",
        "media.unknown",
        "",
    ] {
        assert_eq!(request_op_for_task(host_task), None, "{host_task}");
        assert!(task_binding(host_task).is_none(), "{host_task}");
    }

    let play = task_binding(TASK_PLAY).expect("play binding");
    assert_eq!(play.contract, "media");
    assert_eq!(play.revision, "1");
    assert_eq!(play.operation, "play");
    assert_eq!(play.permissions, &["media.playback.write"]);
    assert!(play.confirmation);
    assert_eq!(play.updates, "playback");
    assert_eq!(play.intent_task_id, "task.play");
    assert_eq!(play.control_id, "control.play");
    assert_eq!(play.feedback_source, "media-playback-owner");
    assert_eq!(play.feedback_kind, "confirmed");
    assert_eq!(play.feedback_deadline_ms, 5000);
    assert_eq!(play.feedback_clock, "monotonic");
    let seek = task_binding(TASK_SEEK).expect("seek binding");
    assert_eq!(seek.activation, "absolute");
    assert_eq!(seek.role, "supporting");
    assert_eq!(seek.control_id, "control.seek");

    // Each declared task maps to the expected request op.
    for (task_id, expected_op) in [
        (TASK_PLAY, Op::RequestPlay),
        (TASK_PAUSE, Op::RequestPause),
        (TASK_SEEK, Op::RequestSeek),
        (TASK_STOP, Op::RequestStop),
    ] {
        let mut player = Player::default();
        assert_eq!(
            player.dispatch(Op::Bind as u32, 1, 0),
            outcome::BINDING_CHANGE
        );
        assert_eq!(player.dispatch_task(task_id, 1, 1), outcome::PENDING_ACTION);
        assert_eq!(
            player.pending().map(|pending| pending.op),
            Some(expected_op)
        );
        assert_eq!(player.pending().map(|pending| pending.sequence), Some(1));
        assert_eq!(player.state(), State::Ready);
        assert_eq!(player.effect_count(), 1);
    }

    // Unmapped host tasks are refused without touching pending or sequence.
    let mut player = Player::default();
    assert_eq!(player.dispatch_task(TASK_PLAY, 1, 1), outcome::REFUSED);
    assert_eq!(
        player.dispatch(Op::Bind as u32, 1, 0),
        outcome::BINDING_CHANGE
    );
    assert_eq!(
        player.dispatch_task(TASK_PLAY, 1, 1),
        outcome::PENDING_ACTION
    );
    for host_task in [
        "media.library",
        "media.browse",
        "media.search",
        "media.details",
        "media.track.select",
        "media.resume",
        "media.unknown",
    ] {
        assert_eq!(
            player.dispatch_task(host_task, 1, 2),
            outcome::REFUSED,
            "{host_task} must remain a host implementation"
        );
    }
    assert_eq!(player.pending().map(|p| p.op), Some(Op::RequestPlay));
    assert_eq!(player.pending().map(|p| p.sequence), Some(1));
    assert_eq!(player.sequence(), 1);
    assert_eq!(player.effect_count(), 1);

    // Stale task dispatch uses the same reducer guards.
    assert_eq!(player.dispatch_task(TASK_PLAY, 0, 2), outcome::REFUSED);
    assert_eq!(player.dispatch_task(TASK_PLAY, 1, 1), outcome::REFUSED);
    assert_eq!(player.sequence(), 1);

    // Task dispatch participates in matching feedback, supersession and terminals.
    assert_eq!(
        player.dispatch(Op::ObservedPlaying as u32, 1, 2),
        outcome::OBSERVATION
    );
    assert_eq!(player.state(), State::Playing);
    assert_eq!(player.pending(), None);
    assert_eq!(
        player.dispatch_task(TASK_SEEK, 1, 3),
        outcome::PENDING_ACTION
    );
    assert_eq!(
        player.dispatch_task(TASK_PAUSE, 1, 4),
        outcome::PENDING_ACTION
    );
    assert_eq!(player.pending().map(|p| p.op), Some(Op::RequestPause));
    assert_eq!(player.cancellation_count(), 1);
    assert_eq!(
        player.dispatch(Op::ObservedPaused as u32, 1, 5),
        outcome::OBSERVATION
    );
    assert_eq!(player.pending(), None);
    assert_eq!(player.state(), State::Paused);
    assert_eq!(
        player.dispatch_task(TASK_STOP, 1, 6),
        outcome::PENDING_ACTION
    );
    assert_eq!(
        player.dispatch(Op::ObservedEnded as u32, 1, 7),
        outcome::OBSERVATION
    );
    assert_eq!(player.state(), State::Ended);
    assert_eq!(player.pending(), None);
    assert_eq!(player.cancellation_count(), 1);
    // Terminal state rejects declared task dispatch just like raw dispatch.
    assert_eq!(player.dispatch_task(TASK_PLAY, 1, 8), outcome::REFUSED);
    assert_eq!(player.sequence(), 7);
    // A newer binding restores dispatch by task id.
    assert_eq!(
        player.dispatch(Op::Bind as u32, 2, 0),
        outcome::BINDING_CHANGE
    );
    assert_eq!(
        player.dispatch_task(TASK_PLAY, 2, 1),
        outcome::PENDING_ACTION
    );
}

#[test]
fn raw_abi_exports_drive_one_local_player() {
    ozma_media_intent::reset();
    assert_eq!(ozma_media_intent::state(), 0);
    assert_eq!(ozma_media_intent::dispatch(3, 1, 1), 0);
    assert_eq!(ozma_media_intent::dispatch(1, 1, 0), 3);
    assert_eq!(ozma_media_intent::state(), 1);
    assert_eq!(ozma_media_intent::dispatch(3, 1, 1), 1);
    // Pending play request must not make state report playing.
    assert_eq!(ozma_media_intent::state(), 1);
    assert_eq!(ozma_media_intent::dispatch(7, 1, 2), 2);
    assert_eq!(ozma_media_intent::state(), 2);
    assert_eq!(ozma_media_intent::dispatch(2, 1, 2), 3);
    assert_eq!(ozma_media_intent::state(), 0);
    assert_eq!(ozma_media_intent::dispatch(1, 1, 0), 0);
    assert_eq!(ozma_media_intent::dispatch(1, 2, 0), 3);
    assert_eq!(ozma_media_intent::state(), 1);
    ozma_media_intent::reset();
    assert_eq!(ozma_media_intent::state(), 0);
    assert_eq!(ozma_media_intent::dispatch(1, 1, 0), 3);
    assert_eq!(ozma_media_intent::state(), 1);
}
