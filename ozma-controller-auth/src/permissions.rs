// SPDX-License-Identifier: AGPL-3.0-only
//! Per-node permissions (`controller/permissions.py`) and the owner-change
//! check (D11).
//!
//! Levels: use < manage < admin < owner. The node owner has every level; the
//! owner of the parent machine has every level on its seats; others have the
//! level they were shared at. An unowned node has no restrictions unless the
//! caller asks for `allow_unowned = false`.
//!
//! The node registry is C2's; these functions take the facts they need as a
//! [`NodeAccess`] so C2's `PUT /api/v1/nodes/{id}/owner` can call
//! [`authorize_owner_change`] with its own node record.

use std::collections::BTreeMap;

use crate::authn::Identity;
use crate::scopes::Scope;
use crate::users::UserStore;

/// Permission levels, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Use,
    Manage,
    Admin,
    Owner,
}

impl Level {
    pub fn parse(s: &str) -> Option<Level> {
        match s {
            "use" => Some(Level::Use),
            "manage" => Some(Level::Manage),
            "admin" => Some(Level::Admin),
            "owner" => Some(Level::Owner),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Level::Use => "use",
            Level::Manage => "manage",
            Level::Admin => "admin",
            Level::Owner => "owner",
        }
    }
}

/// The ownership facts of one node.
#[derive(Debug, Clone, Default)]
pub struct NodeAccess {
    /// Empty means unowned.
    pub owner_id: String,
    pub parent_node_id: String,
    /// Owner of the parent machine, when the node is a seat and the parent is known.
    pub parent_owner_id: Option<String>,
    /// `share_permissions`: user ID → level name.
    pub share_permissions: BTreeMap<String, String>,
}

/// `check_node_permission`.
pub fn check_node_permission(node: &NodeAccess, user_id: &str, required: Level, allow_unowned: bool) -> bool {
    if node.owner_id.is_empty() && allow_unowned {
        return true;
    }
    if !user_id.is_empty() && user_id == node.owner_id {
        return true;
    }
    if !node.parent_node_id.is_empty()
        && !user_id.is_empty()
        && node.parent_owner_id.as_deref() == Some(user_id)
    {
        return true;
    }
    node.share_permissions
        .get(user_id)
        .and_then(|l| Level::parse(l))
        .is_some_and(|l| l >= required)
}

/// `get_user_permission_level`.
pub fn permission_level(node: &NodeAccess, user_id: &str) -> Option<Level> {
    if node.owner_id.is_empty() || user_id == node.owner_id {
        return Some(Level::Owner);
    }
    if !node.parent_node_id.is_empty() && node.parent_owner_id.as_deref() == Some(user_id) {
        return Some(Level::Owner);
    }
    node.share_permissions.get(user_id).and_then(|l| Level::parse(l))
}

/// Why an owner change is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OwnerChangeError {
    /// 403: neither admin nor the node's owner.
    #[error("changing the owner of this node needs admin scope or ownership of the node")]
    Forbidden,
    /// 400: the new owner is not a user of this controller.
    #[error("user {0} does not exist")]
    UnknownUser(String),
}

impl OwnerChangeError {
    pub fn status(&self) -> u16 {
        match self {
            OwnerChangeError::Forbidden => 403,
            OwnerChangeError::UnknownUser(_) => 400,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            OwnerChangeError::Forbidden => "owner_change_forbidden",
            OwnerChangeError::UnknownUser(_) => "owner_user_not_found",
        }
    }

    /// The FastAPI-shaped body `{"detail": {"code", "message"}}`.
    pub fn body(&self) -> serde_json::Value {
        serde_json::json!({"detail": {"code": self.code(), "message": self.to_string()}})
    }
}

/// D11: `PUT /api/v1/nodes/{id}/owner` is allowed for a caller with admin
/// scope, or for the node's owner (or its parent machine's owner) with write
/// scope; an unowned node can be claimed by admin only. A non-empty new
/// owner must be an existing user; an empty one clears the owner. The
/// route's own write scope is checked by the edge before this.
pub fn authorize_owner_change(caller: &Identity, node: &NodeAccess, new_owner: &str, users: &UserStore) -> Result<(), OwnerChangeError> {
    let admin = crate::scopes::satisfies(&caller.scopes, Scope::Admin);
    if !admin {
        let uid = caller.user_id();
        let owns = !uid.is_empty() && check_node_permission(node, uid, Level::Owner, false);
        if !owns {
            return Err(OwnerChangeError::Forbidden);
        }
    }
    if !new_owner.is_empty() && users.get(new_owner).is_none() {
        return Err(OwnerChangeError::UnknownUser(new_owner.to_string()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authn::{Identity, Method};

    fn node(owner: &str) -> NodeAccess {
        NodeAccess {
            owner_id: owner.into(),
            share_permissions: [("bob".to_string(), "manage".to_string())].into(),
            ..Default::default()
        }
    }

    #[test]
    fn levels() {
        let n = node("alice");
        assert!(check_node_permission(&n, "alice", Level::Owner, true));
        assert!(check_node_permission(&n, "bob", Level::Use, true));
        assert!(!check_node_permission(&n, "bob", Level::Admin, true));
        assert!(!check_node_permission(&n, "carol", Level::Use, true));
        assert!(check_node_permission(&node(""), "carol", Level::Owner, true));
        assert!(!check_node_permission(&node(""), "carol", Level::Use, false));
        let seat = NodeAccess {
            owner_id: "x".into(),
            parent_node_id: "m".into(),
            parent_owner_id: Some("carol".into()),
            ..Default::default()
        };
        assert_eq!(permission_level(&seat, "carol"), Some(Level::Owner));
        assert_eq!(permission_level(&node("alice"), "bob"), Some(Level::Manage));
    }

    #[test]
    fn owner_change_rules() {
        let dir = tempfile::tempdir().unwrap();
        let users = UserStore::open(dir.path().join("users.json"));
        let alice = users.create_user("alice", "A", "", "", "member").unwrap();
        let bob = users.create_user("bob", "B", "", "", "member").unwrap();
        let member = |u: &str| Identity::user(u, vec![Scope::Read, Scope::Write], Method::Jwt);
        let admin = Identity::user("admin", crate::scopes::ALL.to_vec(), Method::Jwt);
        let owned = node(&alice.id);
        // The owner may hand over to an existing user; others may not.
        assert_eq!(authorize_owner_change(&member(&alice.id), &owned, &bob.id, &users), Ok(()));
        assert_eq!(authorize_owner_change(&member(&bob.id), &owned, &bob.id, &users), Err(OwnerChangeError::Forbidden));
        // Unowned nodes: admin only.
        assert_eq!(authorize_owner_change(&member(&bob.id), &node(""), &bob.id, &users), Err(OwnerChangeError::Forbidden));
        assert_eq!(authorize_owner_change(&admin, &node(""), &bob.id, &users), Ok(()));
        // The new owner must exist; clearing is allowed.
        assert!(matches!(authorize_owner_change(&admin, &owned, "user-owner-1", &users), Err(OwnerChangeError::UnknownUser(_))));
        assert_eq!(authorize_owner_change(&member(&alice.id), &owned, "", &users), Ok(()));
    }
}
