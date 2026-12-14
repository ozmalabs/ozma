// SPDX-License-Identifier: AGPL-3.0-only
//! Scopes and the rule that decides whether held scopes satisfy a route.
//!
//! Revision 2 (A4.2): admin ⊇ write ⊇ read. The core sends the granted set
//! unexpanded and a route's scope is met by it or a higher one. Draft 1's
//! exact membership is kept as [`ScopeRule::Exact`] for comparison only.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Read,
    Write,
    Admin,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Read => "read",
            Scope::Write => "write",
            Scope::Admin => "admin",
        }
    }
}

/// How held scopes are compared with a required scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScopeRule {
    /// Draft 1 (A4.1): the required scope must be held literally.
    Exact,
    /// Revision 2 (A4.2): admin implies write implies read.
    #[default]
    Hierarchy,
}

impl ScopeRule {
    pub fn satisfies(self, held: &[Scope], required: Scope) -> bool {
        match self {
            ScopeRule::Exact => held.contains(&required),
            ScopeRule::Hierarchy => held.iter().any(|s| *s >= required),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        assert!(!ScopeRule::Exact.satisfies(&[Scope::Admin], Scope::Read));
        assert!(ScopeRule::Hierarchy.satisfies(&[Scope::Admin], Scope::Read));
        assert!(!ScopeRule::Hierarchy.satisfies(&[Scope::Read], Scope::Write));
    }
}
