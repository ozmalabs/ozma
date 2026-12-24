//! Independent Rust lifecycle policy for the E2 recovery rows.
//!
//! This crate is a recovery-only policy model.  It is not linked into the
//! existing `intent_pilot` CLI or into a production browser shell.  It gives
//! deterministic, testable state transitions for invalidation, scoped-session
//! purges, B2 pressure decisions, restore revalidation and handoff focus.

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: u64,
    pub revision: u64,
    pub label: String,
}

impl Row {
    pub fn new(id: u64, revision: u64, label: &str) -> Self {
        Self {
            id,
            revision,
            label: label.to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyError {
    NeedsFreshRead,
    StaleTarget,
    UnknownTarget,
    DuplicateRow,
    DuplicateCursor,
    GenerationGap,
    InvalidMutation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invalidated {
    pub reason: &'static str,
    pub generation: u64,
    pub needs_fresh_read: bool,
}

#[derive(Clone, Debug)]
pub struct ViewSnapshot {
    pub generation: u64,
    pub seq: u64,
    pub cursor: Option<String>,
    pub rows: Vec<Row>,
    pub selected: Option<u64>,
    pub valid: bool,
}

#[derive(Clone, Debug)]
pub enum Event {
    Edit { seq: u64, row: Row },
    Delete { seq: u64, id: u64 },
    Add { seq: u64, row: Row },
}

impl Event {
    pub fn seq(&self) -> u64 {
        match self {
            Event::Edit { seq, .. } | Event::Delete { seq, .. } | Event::Add { seq, .. } => *seq,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ViewPolicy {
    generation: u64,
    needs_fresh_read: bool,
    snapshot: Option<ViewSnapshot>,
    last_invalidation: Option<Invalidated>,
}

impl ViewPolicy {
    pub fn new() -> Self {
        Self {
            generation: 1,
            needs_fresh_read: true,
            snapshot: None,
            last_invalidation: None,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn needs_fresh_read(&self) -> bool {
        self.needs_fresh_read
    }

    pub fn last_invalidation(&self) -> Option<&Invalidated> {
        self.last_invalidation.as_ref()
    }

    pub fn snapshot(&self) -> Option<&ViewSnapshot> {
        self.snapshot.as_ref()
    }

    fn next_generation(&mut self) -> u64 {
        self.generation = self.generation.saturating_add(1);
        self.generation
    }

    fn validate_unique(rows: &[Row]) -> Result<(), PolicyError> {
        let mut seen = BTreeMap::new();
        for row in rows {
            if row.id == 0 || seen.insert(row.id, true).is_some() {
                return Err(PolicyError::DuplicateRow);
            }
        }
        Ok(())
    }

    pub fn invalidate(&mut self, reason: &'static str) -> Invalidated {
        let generation = self.next_generation();
        if let Some(snapshot) = self.snapshot.as_mut() {
            snapshot.valid = false;
            snapshot.rows.clear();
            snapshot.selected = None;
            snapshot.generation = generation;
        }
        self.needs_fresh_read = true;
        let invalidation = Invalidated {
            reason,
            generation,
            needs_fresh_read: true,
        };
        self.last_invalidation = Some(invalidation.clone());
        invalidation
    }

    pub fn fresh_read(
        &mut self,
        seq: u64,
        rows: Vec<Row>,
        cursor: Option<String>,
    ) -> Result<u64, PolicyError> {
        if let Err(error) = Self::validate_unique(&rows) {
            self.invalidate("duplicate-row");
            return Err(error);
        }
        let existing_selection = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.selected)
            .filter(|selected| rows.iter().any(|row| row.id == *selected));
        let generation = self.next_generation();
        self.snapshot = Some(ViewSnapshot {
            generation,
            seq,
            cursor,
            rows,
            selected: existing_selection,
            valid: true,
        });
        self.needs_fresh_read = false;
        Ok(generation)
    }

    /// Reconcile a same-entity list whose visible labels are identical.
    /// A changed order invalidates the snapshot rather than targeting by
    /// label or position.
    pub fn reconcile_order(&mut self, incoming: Vec<Row>) -> Result<(), PolicyError> {
        if self.needs_fresh_read {
            return Err(PolicyError::NeedsFreshRead);
        }
        if let Err(error) = Self::validate_unique(&incoming) {
            self.invalidate("duplicate-row");
            return Err(error);
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            self.invalidate("missing-snapshot");
            return Err(PolicyError::NeedsFreshRead);
        };
        let before: Vec<u64> = snapshot.rows.iter().map(|row| row.id).collect();
        let after: Vec<u64> = incoming.iter().map(|row| row.id).collect();
        if before != after {
            self.invalidate("reorder-identical-labels");
            return Err(PolicyError::NeedsFreshRead);
        }
        Ok(())
    }

    pub fn delete_selected(&mut self, id: u64) -> Result<(), PolicyError> {
        if self.needs_fresh_read {
            return Err(PolicyError::NeedsFreshRead);
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            self.invalidate("missing-snapshot");
            return Err(PolicyError::NeedsFreshRead);
        };
        if !snapshot.rows.iter().any(|row| row.id == id) {
            self.invalidate("delete-unknown-target");
            return Err(PolicyError::UnknownTarget);
        }
        if snapshot.selected == Some(id) || snapshot.selected.is_none() {
            self.invalidate("delete-selected-row");
            return Ok(());
        }
        if let Some(snapshot) = self.snapshot.as_mut() {
            snapshot.rows.retain(|row| row.id != id);
        }
        let generation = self.next_generation();
        if let Some(snapshot) = self.snapshot.as_mut() {
            snapshot.generation = generation;
        }
        Ok(())
    }

    pub fn select(&mut self, id: Option<u64>) -> Result<(), PolicyError> {
        if self.needs_fresh_read {
            return Err(PolicyError::NeedsFreshRead);
        }
        if let Some(selected) = id {
            let exists = self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.rows.iter().any(|row| row.id == selected));
            if !exists {
                return Err(PolicyError::UnknownTarget);
            }
        }
        if let Some(snapshot) = self.snapshot.as_mut() {
            snapshot.selected = id;
        }
        Ok(())
    }

    pub fn remount(&mut self) -> Invalidated {
        self.invalidate("remount")
    }

    pub fn apply_older_page(
        &mut self,
        requested_cursor: &str,
        rows: Vec<Row>,
        next: Option<String>,
    ) -> Result<u64, PolicyError> {
        if self.needs_fresh_read {
            return Err(PolicyError::NeedsFreshRead);
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            self.invalidate("missing-snapshot");
            return Err(PolicyError::NeedsFreshRead);
        };
        if requested_cursor != "older" || snapshot.cursor.as_deref() != Some("older") {
            self.invalidate("duplicate-cursor");
            return Err(PolicyError::DuplicateCursor);
        }
        if next.is_some() {
            self.invalidate("duplicate-cursor");
            return Err(PolicyError::DuplicateCursor);
        }
        if Self::validate_unique(&rows).is_err()
            || rows.iter().any(|row| snapshot.rows.iter().any(|old| old.id == row.id))
        {
            self.invalidate("duplicate-row");
            return Err(PolicyError::DuplicateRow);
        }
        let generation = self.next_generation();
        if let Some(snapshot) = self.snapshot.as_mut() {
            let mut combined = rows;
            combined.append(&mut snapshot.rows);
            snapshot.rows = combined;
            snapshot.cursor = next;
            snapshot.generation = generation;
        }
        Ok(generation)
    }

    pub fn apply_events(&mut self, after: u64, events: Vec<Event>) -> Result<u64, PolicyError> {
        if self.needs_fresh_read {
            return Err(PolicyError::NeedsFreshRead);
        }
        let Some(snapshot) = self.snapshot.clone() else {
            self.invalidate("missing-snapshot");
            return Err(PolicyError::NeedsFreshRead);
        };
        if snapshot.seq != after {
            self.invalidate("generation-gap");
            return Err(PolicyError::GenerationGap);
        }
        let mut working = snapshot.rows.clone();
        let mut expected = after;
        let mut deleted_selected = false;
        for event in &events {
            let next = expected.checked_add(1).ok_or(PolicyError::GenerationGap)?;
            if event.seq() != next {
                self.invalidate("generation-gap");
                return Err(PolicyError::GenerationGap);
            }
            match event {
                Event::Edit { row, .. } => {
                    let Some(current) = working.iter_mut().find(|item| item.id == row.id) else {
                        self.invalidate("invalid-mutation");
                        return Err(PolicyError::InvalidMutation);
                    };
                    if row.revision != current.revision + 1 {
                        self.invalidate("invalid-mutation");
                        return Err(PolicyError::InvalidMutation);
                    }
                    *current = row.clone();
                }
                Event::Delete { id, .. } => {
                    if !working.iter().any(|row| row.id == *id) {
                        self.invalidate("invalid-mutation");
                        return Err(PolicyError::InvalidMutation);
                    }
                    if snapshot.selected == Some(*id) {
                        deleted_selected = true;
                    }
                    working.retain(|row| row.id != *id);
                }
                Event::Add { row, .. } => {
                    if row.revision != 1 || working.iter().any(|item| item.id == row.id) {
                        self.invalidate("invalid-mutation");
                        return Err(PolicyError::InvalidMutation);
                    }
                    working.push(row.clone());
                }
            }
            expected = next;
        }
        if deleted_selected {
            self.invalidate("delete-selected-row");
            return Err(PolicyError::NeedsFreshRead);
        }
        if Self::validate_unique(&working).is_err() {
            self.invalidate("duplicate-row");
            return Err(PolicyError::DuplicateRow);
        }
        let generation = self.next_generation();
        if let Some(snapshot) = self.snapshot.as_mut() {
            snapshot.rows = working;
            snapshot.seq = expected;
            snapshot.generation = generation;
        }
        Ok(generation)
    }

    pub fn dispatch(&self, target_id: u64, target_generation: u64) -> Result<(), PolicyError> {
        if self.needs_fresh_read {
            return Err(PolicyError::NeedsFreshRead);
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            return Err(PolicyError::NeedsFreshRead);
        };
        if !snapshot.valid || snapshot.generation != target_generation {
            return Err(PolicyError::StaleTarget);
        }
        if !snapshot.rows.iter().any(|row| row.id == target_id) {
            return Err(PolicyError::StaleTarget);
        }
        Ok(())
    }
}

impl Default for ViewPolicy {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub id: u64,
    pub generation: u64,
    pub profile: String,
    pub tenant: String,
    pub channel: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompleteOutcome {
    Painted,
    DroppedStale,
}

#[derive(Clone, Debug)]
pub struct SessionPolicy {
    pub profile: String,
    pub tenant: String,
    pub grant: String,
    pub disabled: bool,
    pub generation: u64,
    next_ticket: u64,
    pub rows: Vec<Row>,
    pub cache: BTreeMap<String, Vec<Row>>,
    pub selected: Option<u64>,
    pub dropped_late: u32,
    pub painted: u32,
    pub cross_profile_denied: u32,
}

impl SessionPolicy {
    pub fn new(profile: &str, tenant: &str) -> Self {
        Self {
            profile: profile.to_owned(),
            tenant: tenant.to_owned(),
            grant: "active".to_owned(),
            disabled: false,
            generation: 1,
            next_ticket: 1,
            rows: Vec::new(),
            cache: BTreeMap::new(),
            selected: None,
            dropped_late: 0,
            painted: 0,
            cross_profile_denied: 0,
        }
    }

    fn clear_scoped(&mut self) {
        self.rows.clear();
        self.cache.clear();
        self.selected = None;
    }

    fn bump(&mut self) {
        self.generation = self.generation.saturating_add(1);
    }

    pub fn begin_request_for(
        &mut self,
        profile: &str,
        tenant: &str,
        channel: &str,
    ) -> Result<Ticket, &'static str> {
        if self.disabled || self.grant != "active" {
            return Err("not-active");
        }
        if profile != self.profile || tenant != self.tenant {
            self.cross_profile_denied += 1;
            return Err("cross-profile");
        }
        let ticket = Ticket {
            id: self.next_ticket,
            generation: self.generation,
            profile: profile.to_owned(),
            tenant: tenant.to_owned(),
            channel: channel.to_owned(),
        };
        self.next_ticket += 1;
        Ok(ticket)
    }

    pub fn begin_request(&mut self, channel: &str) -> Result<Ticket, &'static str> {
        let profile = self.profile.clone();
        let tenant = self.tenant.clone();
        self.begin_request_for(&profile, &tenant, channel)
    }

    pub fn complete(
        &mut self,
        ticket: &Ticket,
        data_tenant: &str,
        rows: Vec<Row>,
    ) -> CompleteOutcome {
        if ticket.generation != self.generation
            || ticket.profile != self.profile
            || ticket.tenant != self.tenant
            || data_tenant != self.tenant
            || self.disabled
            || self.grant != "active"
        {
            self.dropped_late += 1;
            return CompleteOutcome::DroppedStale;
        }
        self.painted += 1;
        self.rows = rows.clone();
        self.cache.insert(
            format!("{}:{}:{}", ticket.profile, ticket.tenant, ticket.channel),
            rows,
        );
        CompleteOutcome::Painted
    }

    pub fn switch_tenant(&mut self, profile: &str, tenant: &str) {
        self.bump();
        self.profile = profile.to_owned();
        self.tenant = tenant.to_owned();
        self.grant = "active".to_owned();
        self.disabled = false;
        self.clear_scoped();
    }

    pub fn logout(&mut self) {
        self.bump();
        self.profile.clear();
        self.tenant.clear();
        self.grant = "logged-out".to_owned();
        self.disabled = false;
        self.clear_scoped();
    }

    pub fn revoke(&mut self) {
        self.bump();
        self.grant = "revoked".to_owned();
        self.disabled = false;
        self.clear_scoped();
    }

    pub fn disable(&mut self) {
        self.bump();
        self.grant = "disabled".to_owned();
        self.disabled = true;
        self.clear_scoped();
    }

    pub fn has_scoped_data(&self) -> bool {
        !self.rows.is_empty() || !self.cache.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PressureResult {
    pub tab: &'static str,
    pub action: &'static str,
    pub reason: &'static str,
    pub exception: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub struct Tab {
    pub id: &'static str,
    pub dirty_edit: bool,
    pub active_media: bool,
    pub call: bool,
    pub download: bool,
    pub pinned: bool,
    pub eligibility_known: bool,
    pub draft: String,
}

impl Tab {
    pub fn clean(id: &'static str) -> Self {
        Self {
            id,
            dirty_edit: false,
            active_media: false,
            call: false,
            download: false,
            pinned: false,
            eligibility_known: true,
            draft: String::new(),
        }
    }
}

pub fn pressure_actions(tabs: &[Tab], level: &str) -> Vec<PressureResult> {
    tabs.iter()
        .map(|tab| {
            let protected = if tab.dirty_edit {
                Some("dirty-edit")
            } else if tab.active_media {
                Some("active-media")
            } else if tab.call {
                Some("call")
            } else if tab.download {
                Some("download")
            } else if tab.pinned {
                Some("pinned")
            } else if !tab.eligibility_known {
                Some("unknown-eligibility")
            } else {
                None
            };
            if let Some(reason) = protected {
                return PressureResult {
                    tab: tab.id,
                    action: "protect",
                    reason,
                    exception: Some(reason),
                };
            }
            let action = match level {
                "critical" => "discard",
                "moderate" => "freeze",
                _ => "throttle",
            };
            PressureResult {
                tab: tab.id,
                action,
                reason: "eligible",
                exception: None,
            }
        })
        .collect()
}

#[derive(Clone, Debug)]
pub struct RestoredTab {
    pub cached: Vec<Row>,
    pub visible: Vec<Row>,
    pub revalidating: bool,
    pub safe_shell: bool,
    pub focus: Option<String>,
    pub draft: String,
    pub post_count: u32,
    pub post_replays: u32,
    pub input_replays: u32,
}

impl RestoredTab {
    pub fn new(cached: Vec<Row>, draft: &str, post_count: u32) -> Self {
        Self {
            cached,
            visible: Vec::new(),
            revalidating: false,
            safe_shell: false,
            focus: None,
            draft: draft.to_owned(),
            post_count,
            post_replays: 0,
            input_replays: 0,
        }
    }

    pub fn begin_restore(&mut self) {
        // Cached content is withheld until revalidation succeeds.
        self.visible.clear();
        self.revalidating = true;
        self.safe_shell = false;
        self.focus = None;
    }

    pub fn revalidate_success(&mut self, fresh: Vec<Row>, verified_target: Option<&str>) {
        self.revalidating = false;
        self.visible = fresh;
        self.cached.clear();
        if let Some(target) = verified_target {
            self.safe_shell = false;
            self.focus = Some(target.to_owned());
        } else {
            self.safe_shell = true;
            self.focus = Some("safe-shell".to_owned());
        }
        self.post_replays = 0;
        self.input_replays = 0;
    }

    pub fn revalidate_failure(&mut self) {
        self.revalidating = false;
        self.visible.clear();
        self.cached.clear();
        self.safe_shell = true;
        self.focus = Some("safe-shell".to_owned());
        self.post_replays = 0;
        self.input_replays = 0;
    }

    pub fn handoff(&self, verified_target: Option<&str>) -> HandoffResult {
        let (focus, safe_shell) = match verified_target {
            Some(target) => (target.to_owned(), false),
            None => ("safe-shell".to_owned(), true),
        };
        HandoffResult {
            forwarded_draft: false,
            forwarded_keystrokes: false,
            replayed_post: false,
            focus,
            safe_shell,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffResult {
    pub forwarded_draft: bool,
    pub forwarded_keystrokes: bool,
    pub replayed_post: bool,
    pub focus: String,
    pub safe_shell: bool,
}

pub fn classify_status(status: u16, timeout: bool) -> &'static str {
    if timeout {
        return "unavailable";
    }
    match status {
        401 | 403 => "denied",
        429 => "throttled",
        500..=599 => "unavailable",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(ids: &[(u64, &str)]) -> Vec<Row> {
        ids.iter().map(|(id, label)| Row::new(*id, 1, label)).collect()
    }

    #[test]
    fn reorder_identical_labels_invalidates_and_requires_fresh_read() {
        let mut policy = ViewPolicy::new();
        let generation = policy.fresh_read(0, rows(&[(3, "same"), (4, "same")]), Some("older".into())).unwrap();
        policy.select(Some(4)).unwrap();
        assert_eq!(
            policy.reconcile_order(rows(&[(4, "same"), (3, "same")])),
            Err(PolicyError::NeedsFreshRead)
        );
        assert!(policy.needs_fresh_read());
        assert!(matches!(policy.dispatch(4, generation), Err(PolicyError::NeedsFreshRead)));
        let new_generation = policy
            .fresh_read(0, rows(&[(4, "same"), (3, "same")]), Some("older".into()))
            .unwrap();
        assert_eq!(policy.dispatch(4, new_generation), Ok(()));
        assert!(matches!(policy.dispatch(4, generation), Err(PolicyError::StaleTarget)));
    }

    #[test]
    fn delete_selected_remount_duplicate_cursor_and_gap_invalidate() {
        let mut policy = ViewPolicy::new();
        policy.fresh_read(0, rows(&[(1, "a"), (2, "b"), (3, "c")]), Some("older".into())).unwrap();
        policy.select(Some(2)).unwrap();
        policy.delete_selected(2).unwrap();
        assert!(policy.needs_fresh_read());
        assert!(policy.snapshot().is_some_and(|snapshot| snapshot.rows.is_empty()));

        policy.fresh_read(0, rows(&[(3, "a"), (4, "b")]), Some("older".into())).unwrap();
        policy.remount();
        assert!(policy.needs_fresh_read());

        policy.fresh_read(0, rows(&[(3, "a"), (4, "b")]), Some("older".into())).unwrap();
        assert_eq!(
            policy.apply_older_page("older", rows(&[(1, "a"), (2, "b")]), Some("older".into())),
            Err(PolicyError::DuplicateCursor)
        );
        assert!(policy.needs_fresh_read());

        policy.fresh_read(0, rows(&[(3, "a"), (4, "b")]), None).unwrap();
        let gap = vec![
            Event::Edit { seq: 1, row: Row::new(3, 2, "edited") },
            Event::Add { seq: 3, row: Row::new(5, 1, "added") },
        ];
        assert_eq!(policy.apply_events(0, gap), Err(PolicyError::GenerationGap));
        assert!(policy.needs_fresh_read());
    }

    #[test]
    fn lifecycle_purges_old_rows_and_drops_late_completion() {
        for action in ["tenant", "logout", "revoke", "disable"] {
            let mut session = SessionPolicy::new("one", "demo");
            let first = session.begin_request("a").unwrap();
            assert_eq!(
                session.complete(&first, "demo", rows(&[(101, "old")])),
                CompleteOutcome::Painted
            );
            assert!(session.has_scoped_data());
            let delayed = session.begin_request("b").unwrap();
            match action {
                "tenant" => session.switch_tenant("one-other", "other"),
                "logout" => session.logout(),
                "revoke" => session.revoke(),
                "disable" => session.disable(),
                _ => unreachable!(),
            }
            assert!(!session.has_scoped_data());
            assert_eq!(
                session.complete(&delayed, "demo", rows(&[(102, "late")])),
                CompleteOutcome::DroppedStale
            );
            assert!(!session.has_scoped_data());
            assert_eq!(session.dropped_late, 1);
            if action == "tenant" {
                assert_eq!(session.begin_request_for("one", "demo", "a"), Err("cross-profile"));
                let fresh = session.begin_request("a").unwrap();
                assert_eq!(fresh.tenant, "other");
                assert_eq!(
                    session.complete(&fresh, "other", rows(&[(201, "new")])),
                    CompleteOutcome::Painted
                );
                assert!(session.rows.iter().all(|row| row.label == "new"));
            } else {
                assert!(session.begin_request_for("one", "demo", "a").is_err());
                assert!(session.begin_request("a").is_err());
            }
        }
    }

    #[test]
    fn pressure_protects_dirty_forms_and_unknown_tabs() {
        let mut dirty = Tab::clean("dirty");
        dirty.dirty_edit = true;
        dirty.draft = "unsaved".to_owned();
        let mut unknown = Tab::clean("unknown");
        unknown.eligibility_known = false;
        let mut media = Tab::clean("media");
        media.active_media = true;
        let clean = Tab::clean("clean");
        let results = pressure_actions(&[dirty.clone(), unknown, media, clean], "critical");
        assert_eq!(results[0].action, "protect");
        assert_eq!(results[0].reason, "dirty-edit");
        assert_eq!(results[0].exception, Some("dirty-edit"));
        assert_eq!(results[1].action, "protect");
        assert_eq!(results[2].action, "protect");
        assert_eq!(results[3].action, "discard");
        assert_eq!(dirty.draft, "unsaved");
    }

    #[test]
    fn restore_revalidates_before_exposing_and_handoff_never_forwards_draft() {
        let mut tab = RestoredTab::new(rows(&[(1, "cached-old")]), "unsaved draft", 1);
        tab.begin_restore();
        assert!(tab.visible.is_empty());
        assert!(tab.revalidating);
        tab.revalidate_success(rows(&[(1, "fresh")]), Some("row-3"));
        assert_eq!(tab.visible[0].label, "fresh");
        assert_eq!(tab.focus.as_deref(), Some("row-3"));
        assert_eq!(tab.post_count, 1);
        assert_eq!(tab.post_replays, 0);
        assert_eq!(tab.input_replays, 0);

        let mut failed = RestoredTab::new(rows(&[(1, "cached-old")]), "", 0);
        failed.begin_restore();
        failed.revalidate_failure();
        assert!(failed.visible.is_empty());
        assert!(failed.safe_shell);
        assert_eq!(failed.focus.as_deref(), Some("safe-shell"));

        let handoff = tab.handoff(Some("row-3"));
        assert!(!handoff.forwarded_draft);
        assert!(!handoff.forwarded_keystrokes);
        assert!(!handoff.replayed_post);
        assert_eq!(handoff.focus, "row-3");
        let fallback = tab.handoff(None);
        assert!(fallback.safe_shell);
        assert_eq!(fallback.focus, "safe-shell");
    }

    #[test]
    fn status_classification_is_semantic() {
        assert_eq!(classify_status(401, false), "denied");
        assert_eq!(classify_status(403, false), "denied");
        assert_eq!(classify_status(429, false), "throttled");
        assert_eq!(classify_status(503, false), "unavailable");
        assert_eq!(classify_status(200, true), "unavailable");
    }
}
