// SPDX-License-Identifier: AGPL-3.0-only
//! Focus transitions on the registry's persisted state.
//!
//! These are the only functions that write [`Focus`]. They run inside the
//! registry's commit (`NodeRegistry::commit`), so focus, the node list and
//! the tokens are persisted together in one fsync'd file (D4) and a focus
//! change can never refer to a node the same commit removed. `switch` and
//! `unbound_scenario` change focus only and are written asynchronously;
//! `node_removed` runs inside a removal and is written before it returns
//! (C3.1, [`crate::focus`]).
//!
//! Rules:
//!
//! * `switch(node, scenario)`: the node must be registered, otherwise
//!   [`FocusError::NotFound`] and nothing changes (D5: a scenario bound to an
//!   offline node does not become active). On success the active node is set
//!   and the scenario is set to `scenario` or cleared when there is none (D5:
//!   a direct activation never leaves an earlier scenario's ID behind).
//! * `unbound_scenario(scenario)`: a scenario with no bound node. Focus stays
//!   where it is; the scenario becomes the active one, as in Python.
//! * `node_removed(node)`: when the active node leaves, the active node is
//!   cleared, and so is a scenario that was bound to it. `focus.changed` is
//!   published (D9).
//!
//! Every successful transition publishes `focus.changed`, including a switch
//! to the node that is already active (Python publishes `node.switched` each
//! time).

use serde_json::{json, Map};

use super::FocusError;
use crate::nodes::events::{CoreEvent, FOCUS_CHANGED};
use crate::nodes::store::{Focus, PersistedState};

/// Contract bound on `scenario_id` (`rpc.focus.activate.request`).
pub const SCENARIO_ID_MAX: usize = 128;

pub(crate) fn validate_scenario_id(id: &str) -> Result<(), FocusError> {
    if id.is_empty() || id.len() > SCENARIO_ID_MAX {
        return Err(FocusError::InvalidRequest(format!(
            "scenario_id must be 1 to {SCENARIO_ID_MAX} bytes"
        )));
    }
    Ok(())
}

/// The outcome of a switch (`rpc.focus.activate.response`).
#[derive(Debug, Clone, PartialEq)]
pub struct Switched {
    pub active_node_id: String,
    pub previous_node_id: Option<String>,
    pub scenario_id: Option<String>,
}

fn changed(previous: Option<&str>, focus: &Focus) -> CoreEvent {
    let mut data = Map::new();
    data.insert("active_node_id".into(), json!(focus.active_node_id));
    data.insert("previous_node_id".into(), json!(previous));
    data.insert("scenario_id".into(), json!(focus.scenario_id));
    CoreEvent {
        topic: FOCUS_CHANGED.into(),
        data,
    }
}

pub(crate) fn switch(
    st: &mut PersistedState,
    node_id: &str,
    scenario_id: Option<String>,
) -> Result<(Switched, CoreEvent), FocusError> {
    if let Some(s) = &scenario_id {
        validate_scenario_id(s)?;
    }
    if !st.nodes.iter().any(|n| n.id == node_id) {
        return Err(FocusError::NotFound(node_id.to_string()));
    }
    let previous = st.focus.active_node_id.replace(node_id.to_string());
    st.focus.scenario_bound = scenario_id.is_some();
    st.focus.scenario_id = scenario_id;
    let ev = changed(previous.as_deref(), &st.focus);
    Ok((
        Switched {
            active_node_id: node_id.to_string(),
            previous_node_id: previous,
            scenario_id: st.focus.scenario_id.clone(),
        },
        ev,
    ))
}

pub(crate) fn unbound_scenario(st: &mut PersistedState, scenario_id: String) -> Result<CoreEvent, FocusError> {
    validate_scenario_id(&scenario_id)?;
    st.focus.scenario_id = Some(scenario_id);
    st.focus.scenario_bound = false;
    let active = st.focus.active_node_id.clone();
    Ok(changed(active.as_deref(), &st.focus))
}

pub(crate) fn node_removed(st: &mut PersistedState, node_id: &str) -> Option<CoreEvent> {
    if st.focus.active_node_id.as_deref() != Some(node_id) {
        return None;
    }
    st.focus.active_node_id = None;
    if st.focus.scenario_bound {
        st.focus.scenario_id = None;
        st.focus.scenario_bound = false;
    }
    Some(changed(Some(node_id), &st.focus))
}
