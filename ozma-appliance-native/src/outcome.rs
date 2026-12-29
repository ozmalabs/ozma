//! Presentation only: never use a receipt to write the observed timeline.
use super::{Event, Model};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Pending,
    Confirmed,
    Unknown,
    Denied,
    Reconciled,
    Unsent,
}

impl Outcome {
    pub(crate) fn color(self) -> u32 {
        match self {
            Self::Confirmed => 0x60e4ce,
            Self::Pending => 0xcbd9ee,
            Self::Denied | Self::Unsent => 0xffab99,
            Self::Unknown | Self::Reconciled => 0xffcc72,
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Pending => "Waiting for the player…",
            Self::Confirmed => "Playback confirmed",
            Self::Unknown => "Change unconfirmed   ·   Check playback",
            Self::Denied => "Control unavailable   ·   Refresh required",
            Self::Reconciled => "Showing current playback   ·   Change unconfirmed",
            Self::Unsent => "Request not sent   ·   Try again",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Notice {
    // Presentation only, scoped to this publication; never restore an edit.
    pub(super) seek_request: Option<(u32, u32)>,
    key: u64,
    state: Outcome,
    until: Option<Instant>,
    pub(super) consumed: bool,
}

impl Model {
    fn receipt_id(&self) -> Option<u32> {
        let Event::Display(s) = &self.event else {
            return None;
        };
        let c = &s.definition["meta"]["ozma_ir"]["composition"];
        match (c.get("media_action"), c.get("intent_action")) {
            (Some(v), None) | (None, Some(v)) => v.as_u64()?.try_into().ok(),
            _ => None,
        }
    }

    pub(crate) fn outcome_label(&self, state: Outcome) -> &'static str {
        if matches!(&self.event,Event::Display(s) if s.definition["meta"]["ozma_ir"]["composition"].get("intent_action").is_some())
        {
            match state {
                Outcome::Pending => "Waiting for a reading…",
                Outcome::Confirmed => "Change confirmed",
                Outcome::Unknown => "Change unconfirmed   ·   Check the device",
                Outcome::Reconciled => "Current reading   ·   Change unconfirmed",
                _ => state.label(),
            }
        } else {
            state.label()
        }
    }

    pub(super) fn blocked_media(&self, id: Option<u32>) -> bool {
        self.notice.is_some_and(|n| n.consumed) && id.is_some() && id == self.receipt_id()
    }

    #[cfg(feature = "network")]
    pub(crate) fn is_media_request(&self, action: &crate::Action) -> bool {
        matches!(action,crate::Action::Invoke{id,..} if Some(*id)==self.receipt_id())
    }

    #[cfg(feature = "network")]
    pub(crate) fn media_sent(&mut self, key: u64, now: Instant) {
        self.notice = Some(Notice {
            seek_request: self.submitted_seek(),
            key,
            state: Outcome::Pending,
            until: Some(now + Duration::from_secs(6)),
            consumed: true,
        });
    }

    #[cfg(feature = "network")]
    pub(crate) fn media_unsent(&mut self, now: Instant) {
        self.edit = None;
        self.notice = Some(Notice {
            seek_request: None,
            key: 0,
            state: Outcome::Unsent,
            until: Some(now + Duration::from_secs(4)),
            consumed: false,
        });
    }

    #[cfg(feature = "network")]
    pub(crate) fn media_result(&mut self, key: u64, state: Outcome, now: Instant) -> bool {
        if self.notice_state() == Some(Outcome::Pending) && self.expire_notice(now) {
            return true;
        }
        let Some(n) = self.notice.as_mut() else {
            return false;
        };
        if n.key != key
            || n.state != Outcome::Pending
            || !matches!(
                state,
                Outcome::Confirmed | Outcome::Denied | Outcome::Unknown
            )
        {
            return false;
        }
        n.state = state;
        n.until = None;
        self.edit = None;
        true
    }

    pub(super) fn replace_notice(&mut self, event: &Event, now: Instant) {
        let Some(old) = self.notice.take() else {
            return;
        };
        let (Event::Display(before), Event::Display(after)) = (&self.event, event) else {
            return;
        };
        let Some(id) = before.definition["id"].as_str() else {
            return;
        };
        let composition = &after.definition["meta"]["ozma_ir"]["composition"];
        if !old.consumed
            || before.generation == after.generation
            || composition["observed_after"] != id
            || self.receipt_id().is_none()
            || ["intent_action", "media_action"].iter().any(|key| {
                composition[*key] != before.definition["meta"]["ozma_ir"]["composition"][*key]
            })
        {
            return;
        }
        let state = match old.state {
            Outcome::Unknown => Outcome::Reconciled,
            Outcome::Confirmed => Outcome::Confirmed,
            _ => return,
        };
        self.notice = Some(Notice {
            seek_request: None,
            key: 0,
            state,
            until: Some(now + Duration::from_secs(3)),
            consumed: false,
        });
    }

    pub(crate) fn notice_deadline(&self) -> Option<Instant> {
        self.notice?.until
    }
    pub(crate) fn notice_state(&self) -> Option<Outcome> {
        Some(self.notice?.state)
    }
    pub(crate) fn expire_notice(&mut self, now: Instant) -> bool {
        if !self.notice_deadline().is_some_and(|end| now >= end) {
            return false;
        }
        if let Some(n) = self.notice.as_mut().filter(|n| n.state == Outcome::Pending) {
            n.state = Outcome::Unknown;
            n.until = None;
            self.edit = None;
        } else {
            self.notice = None;
        }
        true
    }
}
