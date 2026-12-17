// SPDX-License-Identifier: AGPL-3.0-only
//! Roles, scopes and the scope hierarchy admin ⊇ write ⊇ read.
//!
//! Tokens carry the scope list `api.create_token` grants for the role at
//! login (`owner` → read, write, admin; `guest` → read; any other role →
//! read, write). The core checks a required scope through the hierarchy
//! ([`satisfies`], the A4.2 rule [`ozma_capability::scopes::ScopeRule::Hierarchy`]).
//! Python's `has_scope` is "admin, or exactly the scope"; the two agree on
//! every scope list a role can produce.

pub use ozma_capability::scopes::Scope;
use ozma_capability::scopes::ScopeRule;

/// A user role. Unknown role strings behave as `member`, as in Python.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Owner,
    Member,
    Guest,
}

impl Role {
    pub fn parse(s: &str) -> Role {
        match s {
            "owner" => Role::Owner,
            "guest" => Role::Guest,
            _ => Role::Member,
        }
    }

    /// The scopes a login with this role is granted.
    pub fn scopes(self) -> &'static [Scope] {
        match self {
            Role::Owner => &[Scope::Read, Scope::Write, Scope::Admin],
            Role::Member => &[Scope::Read, Scope::Write],
            Role::Guest => &[Scope::Read],
        }
    }

    /// The roles `POST /api/v1/users` accepts.
    pub fn valid_name(s: &str) -> bool {
        matches!(s, "owner" | "member" | "guest")
    }
}

/// Every scope, in Python's `ALL_SCOPES` order.
pub const ALL: [Scope; 3] = [Scope::Read, Scope::Write, Scope::Admin];

pub fn names(scopes: &[Scope]) -> Vec<&'static str> {
    scopes.iter().map(|s| s.as_str()).collect()
}

pub fn parse(name: &str) -> Option<Scope> {
    match name {
        "read" => Some(Scope::Read),
        "write" => Some(Scope::Write),
        "admin" => Some(Scope::Admin),
        _ => None,
    }
}

/// Whether held scopes meet `required` (admin ⊇ write ⊇ read).
pub fn satisfies(held: &[Scope], required: Scope) -> bool {
    ScopeRule::Hierarchy.satisfies(held, required)
}

/// The highest held scope.
pub fn level(held: &[Scope]) -> Option<Scope> {
    held.iter().copied().max()
}

/// Scopes a token still grants for the user's current role (D3): the
/// token's scopes capped at the role's level. A demoted user loses scopes at
/// once; a promoted user's old token does not gain any.
pub fn effective(token_scopes: &[Scope], role: Role) -> Vec<Scope> {
    let cap = level(role.scopes());
    token_scopes.iter().copied().filter(|s| Some(*s) <= cap).collect()
}

/// Expand to the explicit list Python's `has_scope` needs (write → read, write).
pub fn expand(held: &[Scope]) -> Vec<Scope> {
    match level(held) {
        Some(top) => ALL.iter().copied().filter(|s| *s <= top).collect(),
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_scopes_and_hierarchy() {
        assert_eq!(names(Role::parse("owner").scopes()), ["read", "write", "admin"]);
        assert_eq!(names(Role::parse("member").scopes()), ["read", "write"]);
        assert_eq!(names(Role::parse("root").scopes()), ["read", "write"]);
        assert_eq!(names(Role::parse("guest").scopes()), ["read"]);
        assert!(satisfies(&[Scope::Admin], Scope::Read));
        assert!(satisfies(&[Scope::Write], Scope::Read));
        assert!(!satisfies(&[Scope::Read], Scope::Write));
        assert!(!satisfies(&[], Scope::Read));
    }

    #[test]
    fn effective_scopes_follow_the_current_role() {
        let owner_token = Role::Owner.scopes();
        assert_eq!(effective(owner_token, Role::Guest), [Scope::Read]);
        assert_eq!(effective(Role::Guest.scopes(), Role::Owner), [Scope::Read]);
        assert_eq!(expand(&[Scope::Write]), [Scope::Read, Scope::Write]);
    }
}
