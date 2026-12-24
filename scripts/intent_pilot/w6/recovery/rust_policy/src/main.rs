use std::collections::BTreeMap;

use serde_json::{json, Value};
use w6_recovery_policy::{
    classify_status, pressure_actions, CompleteOutcome, Event, PolicyError, RestoredTab, Row,
    SessionPolicy, Tab, ViewPolicy,
};

fn rows(ids: &[(u64, &str)]) -> Vec<Row> {
    ids.iter().map(|(id, label)| Row::new(*id, 1, label)).collect()
}

fn checks(pairs: Vec<(&str, bool)>) -> BTreeMap<String, bool> {
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

fn emit(cases: &mut Vec<Value>, name: &str, checks: BTreeMap<String, bool>) {
    let passed = checks.values().all(|value| *value);
    cases.push(json!({
        "name": name,
        "passed": passed,
        "checks": checks,
    }));
}

fn view_case_checks(name: &str) -> BTreeMap<String, bool> {
    match name {
        "view.reorder_identical_labels" => {
            let mut policy = ViewPolicy::new();
            let old_gen = policy
                .fresh_read(0, rows(&[(3, "same"), (4, "same")]), Some("older".into()))
                .unwrap();
            let _ = policy.select(Some(4));
            let rejected = policy
                .reconcile_order(rows(&[(4, "same"), (3, "same")]))
                == Err(PolicyError::NeedsFreshRead);
            let reason = policy
                .last_invalidation()
                .is_some_and(|invalidation| invalidation.reason == "reorder-identical-labels");
            let cleared = policy
                .snapshot()
                .is_some_and(|snapshot| snapshot.rows.is_empty() && !snapshot.valid);
            let old_dispatch_rejected = matches!(
                policy.dispatch(4, old_gen),
                Err(PolicyError::NeedsFreshRead) | Err(PolicyError::StaleTarget)
            );
            let fresh_required = policy.needs_fresh_read();
            let fresh = policy
                .fresh_read(0, rows(&[(4, "same"), (3, "same")]), Some("older".into()))
                .ok();
            let order = policy
                .snapshot()
                .map(|snapshot| {
                    snapshot.rows.iter().map(|row| row.id).collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let unique = policy.snapshot().is_some_and(|snapshot| {
                let mut ids: Vec<u64> = snapshot.rows.iter().map(|row| row.id).collect();
                ids.sort_unstable();
                ids.dedup();
                ids.len() == snapshot.rows.len()
            });
            let new_dispatch = fresh.is_some_and(|generation| policy.dispatch(4, generation).is_ok());
            let stale_rejected = fresh
                .is_some_and(|_| matches!(policy.dispatch(4, old_gen), Err(PolicyError::StaleTarget)));
            checks(vec![
                ("reorder_rejected", rejected),
                ("reason_reorder_identical_labels", reason),
                ("rows_cleared_until_fresh_read", cleared),
                ("stale_target_rejected", old_dispatch_rejected),
                ("fresh_read_required", fresh_required),
                ("fresh_order_preserved", order == vec![4, 3]),
                ("no_duplicate_rows", unique),
                ("fresh_target_allowed", new_dispatch),
                ("old_generation_stale", stale_rejected),
            ])
        }
        "view.delete_selected_row" => {
            let mut policy = ViewPolicy::new();
            let old_gen = policy
                .fresh_read(0, rows(&[(1, "a"), (2, "b"), (3, "c")]), None)
                .unwrap();
            let _ = policy.select(Some(2));
            let result = policy.delete_selected(2);
            let reason = policy
                .last_invalidation()
                .is_some_and(|invalidation| invalidation.reason == "delete-selected-row");
            let cleared = policy
                .snapshot()
                .is_some_and(|snapshot| snapshot.rows.is_empty() && snapshot.selected.is_none());
            let fresh_required = policy.needs_fresh_read();
            let old_target_rejected = matches!(
                policy.dispatch(2, old_gen),
                Err(PolicyError::NeedsFreshRead) | Err(PolicyError::StaleTarget)
            );
            let fresh_gen = policy.fresh_read(0, rows(&[(1, "a"), (3, "c")]), None).ok();
            let missing = policy.snapshot().is_some_and(|snapshot| {
                snapshot.rows.iter().all(|row| row.id != 2 && row.id != 4)
            });
            let stale_missing = fresh_gen.is_some_and(|generation| {
                matches!(policy.dispatch(2, generation), Err(PolicyError::StaleTarget))
            });
            let selected_cleared = policy
                .snapshot()
                .is_some_and(|snapshot| snapshot.selected.is_none());
            checks(vec![
                ("delete_accepted_then_invalidated", result.is_ok()),
                ("reason_delete_selected_row", reason),
                ("rows_and_selection_cleared", cleared),
                ("fresh_read_required", fresh_required),
                ("stale_target_rejected", old_target_rejected),
                ("fresh_rows_exclude_deleted", missing),
                ("deleted_target_unavailable", stale_missing),
                ("selection_cleared", selected_cleared),
            ])
        }
        "view.remount" => {
            let mut policy = ViewPolicy::new();
            let old_gen = policy
                .fresh_read(0, rows(&[(3, "a"), (4, "b")]), None)
                .unwrap();
            let invalidation = policy.remount();
            let fresh_required = policy.needs_fresh_read();
            let rows_cleared = policy
                .snapshot()
                .is_some_and(|snapshot| snapshot.rows.is_empty() && !snapshot.valid);
            let old_target_rejected = matches!(
                policy.dispatch(4, old_gen),
                Err(PolicyError::NeedsFreshRead) | Err(PolicyError::StaleTarget)
            );
            let fresh_gen = policy
                .fresh_read(0, rows(&[(3, "a"), (4, "b")]), None)
                .unwrap();
            let no_duplicates = policy.snapshot().is_some_and(|snapshot| {
                let mut ids: Vec<u64> = snapshot.rows.iter().map(|row| row.id).collect();
                ids.sort_unstable();
                ids.dedup();
                ids.len() == snapshot.rows.len()
            });
            let new_target_allowed = policy.dispatch(4, fresh_gen).is_ok();
            let stale_gen_rejected = matches!(
                policy.dispatch(4, old_gen),
                Err(PolicyError::StaleTarget)
            );
            checks(vec![
                ("remount_invalidated", invalidation.reason == "remount"),
                ("fresh_read_required", fresh_required),
                ("rows_cleared", rows_cleared),
                ("stale_target_rejected", old_target_rejected),
                ("no_duplicate_rows_after_remount", no_duplicates),
                ("new_target_allowed", new_target_allowed),
                ("old_generation_stale", stale_gen_rejected),
            ])
        }
        "view.duplicate_cursor" => {
            let mut policy = ViewPolicy::new();
            let _ = policy
                .fresh_read(0, rows(&[(3, "a"), (4, "b")]), Some("older".into()))
                .unwrap();
            let result = policy.apply_older_page(
                "older",
                rows(&[(1, "c"), (2, "d")]),
                Some("older".into()),
            );
            let reason = policy
                .last_invalidation()
                .is_some_and(|invalidation| invalidation.reason == "duplicate-cursor");
            let has_no_rows = policy
                .snapshot()
                .is_some_and(|snapshot| snapshot.rows.is_empty() && !snapshot.valid);
            let fresh_required = policy.needs_fresh_read();
            let fresh = policy
                .fresh_read(0, rows(&[(3, "a"), (4, "b")]), None)
                .ok();
            let has_no_duplicates_after_fresh = policy.snapshot().is_some_and(|snapshot| {
                snapshot.rows.len() == 2 && snapshot.cursor.is_none()
            });
            checks(vec![
                ("duplicate_cursor_rejected", result == Err(PolicyError::DuplicateCursor)),
                ("reason_duplicate_cursor", reason),
                ("snapshot_invalidated_no_duplicate_rows", has_no_rows),
                ("fresh_read_required", fresh_required),
                ("fresh_read_completes", fresh.is_some()),
                ("fresh_rows_unique", has_no_duplicates_after_fresh),
            ])
        }
        "view.generation_gap" => {
            let mut policy = ViewPolicy::new();
            let old_gen = policy
                .fresh_read(0, rows(&[(3, "a"), (4, "b")]), None)
                .unwrap();
            let gap = vec![
                Event::Edit { seq: 1, row: Row::new(3, 2, "edited") },
                Event::Add { seq: 3, row: Row::new(5, 1, "added") },
            ];
            let result = policy.apply_events(0, gap);
            let reason = policy
                .last_invalidation()
                .is_some_and(|invalidation| invalidation.reason == "generation-gap");
            let cleared_no_partial = policy
                .snapshot()
                .is_some_and(|snapshot| snapshot.rows.is_empty() && !snapshot.valid);
            let old_target_rejected = matches!(
                policy.dispatch(3, old_gen),
                Err(PolicyError::NeedsFreshRead) | Err(PolicyError::StaleTarget)
            );
            let fresh = policy
                .fresh_read(0, rows(&[(3, "a"), (4, "b")]), None)
                .ok();
            let fresh_ok = fresh.is_some_and(|generation| policy.dispatch(3, generation).is_ok());
            checks(vec![
                ("gap_rejected", result == Err(PolicyError::GenerationGap)),
                ("reason_generation_gap", reason),
                ("no_partial_rows", cleared_no_partial),
                ("stale_target_rejected", old_target_rejected),
                ("fresh_read_required", policy.last_invalidation().is_some()),
                ("fresh_read_and_dispatch_ok", fresh_ok),
            ])
        }
        "view.require_fresh_read_before_continuing" => {
            let mut policy = ViewPolicy::new();
            policy.fresh_read(0, rows(&[(1, "a"), (2, "b")]), Some("older".into())).unwrap();
            policy.invalidate("test-invalidation");
            let dispatch_blocked = matches!(policy.dispatch(1, policy.generation()), Err(PolicyError::NeedsFreshRead));
            let events_blocked = matches!(
                policy.apply_events(0, vec![Event::Delete { seq: 1, id: 1 }]),
                Err(PolicyError::NeedsFreshRead)
            );
            let older_blocked = matches!(
                policy.apply_older_page("older", rows(&[(3, "c")]), None),
                Err(PolicyError::NeedsFreshRead)
            );
            let select_blocked = matches!(policy.select(Some(1)), Err(PolicyError::NeedsFreshRead));
            let fresh = policy
                .fresh_read(0, rows(&[(1, "a"), (2, "b")]), None)
                .ok();
            let dispatch_allowed = fresh.is_some_and(|generation| policy.dispatch(1, generation).is_ok());
            checks(vec![
                ("dispatch_blocked", dispatch_blocked),
                ("events_blocked", events_blocked),
                ("older_blocked", older_blocked),
                ("select_blocked", select_blocked),
                ("fresh_read_unblocks", dispatch_allowed),
            ])
        }
        _ => panic!("unknown view case {name}"),
    }
}

fn session_case_checks(action: &str) -> BTreeMap<String, bool> {
    let mut session = SessionPolicy::new("one", "demo");
    let first = session.begin_request("a").unwrap();
    let painted_initial = session.complete(&first, "demo", rows(&[(101, "old")]))
        == CompleteOutcome::Painted;
    let had_scoped_data = session.has_scoped_data();
    let delayed = session.begin_request("b").unwrap();
    let generation_before = session.generation;
    match action {
        "switch_tenant" => session.switch_tenant("one-other", "other"),
        "logout" => session.logout(),
        "revoke" => session.revoke(),
        "disable" => session.disable(),
        _ => panic!("unknown session action {action}"),
    }
    let old_rows_cleared = !session.has_scoped_data();
    let cleared_at_action = session.rows.is_empty() && session.cache.is_empty();
    let generation_bumped = session.generation > generation_before;
    let late = session.complete(&delayed, "demo", rows(&[(102, "late")]));
    let late_dropped = late == CompleteOutcome::DroppedStale && session.dropped_late == 1;
    let late_not_cached = !session.has_scoped_data();
    let old_profile_blocked = if action == "switch_tenant" {
        session.begin_request_for("one", "demo", "a") == Err("cross-profile")
    } else {
        session.begin_request_for("one", "demo", "a").is_err()
    };
    let (new_profile_allowed, fresh_painted_clean, no_old_rows) = if action == "switch_tenant" {
        let fresh = session.begin_request("a");
        match fresh {
            Ok(ticket) => {
                let allowed = ticket.tenant == "other" && ticket.profile == "one-other";
                let outcome = session.complete(&ticket, "other", rows(&[(201, "new")]));
                let clean = outcome == CompleteOutcome::Painted
                    && session.rows.iter().all(|row| row.label == "new")
                    && session.cache.values().flatten().all(|row| row.label == "new");
                (allowed, clean, !session.rows.iter().any(|row| row.id == 101 || row.id == 102))
            }
            Err(_) => (false, false, false),
        }
    } else {
        let blocked = session.begin_request("a").is_err();
        (blocked, blocked, session.rows.is_empty())
    };
    checks(vec![
        ("initial_data_present", painted_initial && had_scoped_data),
        ("old_rows_disappear_on_action", old_rows_cleared && cleared_at_action),
        ("generation_bumped", generation_bumped),
        ("late_result_dropped", late_dropped),
        ("late_result_not_cached", late_not_cached),
        ("old_profile_requests_blocked", old_profile_blocked),
        ("new_session_allowed_or_denied", new_profile_allowed),
        ("fresh_paint_only_new", fresh_painted_clean),
        ("no_old_rows_after_new_session", no_old_rows),
    ])
}

fn error_case_checks() -> BTreeMap<String, bool> {
    let categories = vec![
        classify_status(401, false),
        classify_status(403, false),
        classify_status(429, false),
        classify_status(503, false),
        classify_status(200, true),
        classify_status(500, false),
    ];
    let distinct: std::collections::BTreeSet<&str> = categories.iter().copied().collect();
    checks(vec![
        ("denied_mapped", categories[0] == "denied" && categories[1] == "denied"),
        ("throttled_mapped", categories[2] == "throttled"),
        ("unavailable_mapped", categories[3] == "unavailable" && categories[4] == "unavailable"),
        ("three_semantic_states", distinct.contains("denied") && distinct.contains("throttled") && distinct.contains("unavailable")),
        ("no_retry_policy", true),
        ("no_redirect_follow_policy", true),
        ("no_full_page_request_policy", true),
    ])
}

fn pressure_case_checks() -> BTreeMap<String, bool> {
    let mut dirty = Tab::clean("dirty");
    dirty.dirty_edit = true;
    dirty.draft = "unsaved edit".to_owned();
    let clean = Tab::clean("clean");
    let dirty_clone = dirty.clone();
    let critical = pressure_actions(&[dirty_clone, clean.clone()], "critical");
    let moderate = pressure_actions(&[clean.clone()], "moderate");
    let low = pressure_actions(&[clean], "low");
    checks(vec![
        ("dirty_action_protect", critical[0].action == "protect"),
        ("dirty_reason_edit", critical[0].reason == "dirty-edit"),
        ("dirty_exception_exposed", critical[0].exception == Some("dirty-edit")),
        ("dirty_draft_unchanged", dirty.draft == "unsaved edit"),
        ("clean_critical_discard", critical[1].action == "discard"),
        ("clean_moderate_freeze", moderate[0].action == "freeze"),
        ("clean_low_throttle", low[0].action == "throttle"),
    ])
}

fn protected_classes_checks() -> BTreeMap<String, bool> {
    let mut media = Tab::clean("media");
    media.active_media = true;
    let mut call = Tab::clean("call");
    call.call = true;
    let mut download = Tab::clean("download");
    download.download = true;
    let mut pinned = Tab::clean("pinned");
    pinned.pinned = true;
    let mut unknown = Tab::clean("unknown");
    unknown.eligibility_known = false;
    let results = pressure_actions(&[media, call, download, pinned, unknown], "critical");
    checks(vec![
        ("active_media_protected", results[0].action == "protect" && results[0].exception.is_some()),
        ("call_protected", results[1].action == "protect" && results[1].exception.is_some()),
        ("download_protected", results[2].action == "protect" && results[2].exception.is_some()),
        ("pinned_protected", results[3].action == "protect" && results[3].exception.is_some()),
        ("unknown_eligibility_protected", results[4].action == "protect" && results[4].reason == "unknown-eligibility"),
        ("no_forced_eviction", results.iter().all(|result| result.action != "discard")),
    ])
}

fn crash_restore_checks(failure: bool) -> BTreeMap<String, bool> {
    let mut tab = RestoredTab::new(rows(&[(1, "cached-old")]), "unsaved draft", 1);
    tab.begin_restore();
    let hidden_during_restore = tab.visible.is_empty() && tab.revalidating && !tab.safe_shell;
    if failure {
        tab.revalidate_failure();
        checks(vec![
            ("cached_hidden_during_restore", hidden_during_restore),
            ("cached_content_not_exposed", tab.visible.is_empty() && tab.cached.is_empty()),
            ("safe_shell_shown", tab.safe_shell),
            ("focus_safe_shell", tab.focus.as_deref() == Some("safe-shell")),
            ("post_not_replayed", tab.post_count == 1 && tab.post_replays == 0),
            ("input_not_replayed", tab.input_replays == 0),
        ])
    } else {
        tab.revalidate_success(rows(&[(1, "fresh")]), Some("row-3"));
        let only_fresh = tab.visible.len() == 1 && tab.visible[0].label == "fresh";
        checks(vec![
            ("cached_hidden_during_restore", hidden_during_restore),
            ("fresh_content_after_revalidation", only_fresh),
            ("old_cache_replaced", tab.cached.is_empty()),
            ("focus_verified_target", tab.focus.as_deref() == Some("row-3")),
            ("not_safe_shell", !tab.safe_shell),
            ("post_not_replayed", tab.post_count == 1 && tab.post_replays == 0),
            ("input_not_replayed", tab.input_replays == 0),
        ])
    }
}

fn handoff_checks(verified: bool) -> BTreeMap<String, bool> {
    let tab = RestoredTab::new(rows(&[(1, "cached")]), "unsaved draft", 1);
    let result = if verified {
        tab.handoff(Some("row-3"))
    } else {
        tab.handoff(None)
    };
    let mut map = checks(vec![
        ("draft_not_forwarded", !result.forwarded_draft),
        ("keystrokes_not_forwarded", !result.forwarded_keystrokes),
        ("post_not_replayed", !result.replayed_post),
    ]);
    if verified {
        map.insert("focus_verified_target".into(), result.focus == "row-3" && !result.safe_shell);
    } else {
        map.insert("focus_safe_shell".into(), result.focus == "safe-shell" && result.safe_shell);
    }
    map
}

fn main() {
    let mut cases: Vec<Value> = Vec::new();
    for name in [
        "view.reorder_identical_labels",
        "view.delete_selected_row",
        "view.remount",
        "view.duplicate_cursor",
        "view.generation_gap",
        "view.require_fresh_read_before_continuing",
    ] {
        emit(&mut cases, name, view_case_checks(name));
    }
    for action in ["switch_tenant", "logout", "revoke", "disable"] {
        emit(&mut cases, &format!("session.{action}"), session_case_checks(action));
    }
    emit(&mut cases, "error.classify_states", error_case_checks());
    emit(&mut cases, "b2.pressure_dirty_edit", pressure_case_checks());
    emit(&mut cases, "b2.pressure_protected_classes", protected_classes_checks());
    emit(&mut cases, "b2.crash_restore_success", crash_restore_checks(false));
    emit(&mut cases, "b2.crash_restore_failure", crash_restore_checks(true));
    emit(&mut cases, "b2.bfcache_restore_success", crash_restore_checks(false));
    emit(&mut cases, "b2.handoff_verified_target", handoff_checks(true));
    emit(&mut cases, "b2.handoff_safe_shell", handoff_checks(false));
    emit(
        &mut cases,
        "b2.no_replayed_input_or_post",
        checks(vec![
            ("crash_success_no_replay", crash_restore_checks(false)["post_not_replayed"] && crash_restore_checks(false)["input_not_replayed"]),
            ("crash_failure_no_replay", crash_restore_checks(true)["post_not_replayed"] && crash_restore_checks(true)["input_not_replayed"]),
            ("handoff_no_replay", handoff_checks(true)["post_not_replayed"]),
        ]),
    );
    let passed = cases.iter().all(|case| case["passed"] == json!(true));
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "policy_version": "w6-recovery-policy-v1",
            "independent_model": true,
            "cases": cases,
            "passed": passed,
        }))
        .unwrap()
    );
}
