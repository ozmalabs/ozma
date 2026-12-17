// SPDX-License-Identifier: AGPL-3.0-only
//! Topic matching between subscriptions and published topics.
//!
//! Revision 2 (A4.2): a subscription (never a publication) may end in `.*`
//! after at least two name segments; it matches every topic of the same
//! major with one or more further segments. Events always carry concrete
//! topics.

use crate::manifest::TopicRef;

pub trait TopicMatcher: Send + Sync {
    /// Whether a subscription receives events published on concrete `topic`.
    fn matches(&self, subscription: &TopicRef, topic: &TopicRef) -> bool;
    /// Whether a subscription is a pattern rather than one topic (and so
    /// needs no publisher in the loaded set).
    fn is_pattern(&self, subscription: &TopicRef) -> bool;
}

/// Exact topics plus trailing `.*` wildcards.
#[derive(Debug, Clone, Copy, Default)]
pub struct WildcardTopics;

impl TopicMatcher for WildcardTopics {
    fn matches(&self, subscription: &TopicRef, topic: &TopicRef) -> bool {
        if subscription.major != topic.major {
            return false;
        }
        match subscription.topic.strip_suffix('*') {
            Some(prefix) if subscription.topic.ends_with(".*") => {
                topic.topic.len() > prefix.len() && topic.topic.starts_with(prefix)
            }
            _ => subscription.topic == topic.topic,
        }
    }

    fn is_pattern(&self, subscription: &TopicRef) -> bool {
        subscription.topic.ends_with(".*")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(topic: &str, major: u32) -> TopicRef {
        TopicRef {
            topic: topic.into(),
            major,
        }
    }

    #[test]
    fn wildcard() {
        let m = WildcardTopics;
        let s = t("org.ozma.controller.media.*", 1);
        assert!(m.matches(&s, &t("org.ozma.controller.media.playback-changed", 1)));
        assert!(m.matches(&s, &t("org.ozma.controller.media.a.b", 1)));
        assert!(!m.matches(&s, &t("org.ozma.controller.media", 1)));
        assert!(!m.matches(&s, &t("org.ozma.controller.mediaplayer.started", 1)));
        assert!(!m.matches(&s, &t("org.ozma.controller.media.x", 2)));
    }
}
