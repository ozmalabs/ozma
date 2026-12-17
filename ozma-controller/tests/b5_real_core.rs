// SPDX-License-Identifier: AGPL-3.0-only
//! B5's suites (`ozma-capability/tests/b5_*.rs`) against the real core (C7).
//!
//! The suites are included unchanged; this crate's build script sets
//! `cfg(b5_real_core)`, under which `b5_support::CoreStub` sends every core
//! call to the integrated core built here ([`real_core`]) and passes its
//! answer on when it is schema-valid under the input set's contract (else
//! the stub's sample stands in and the real outcome is recorded). The
//! suites skip, as in `ozma-capability`, unless `OZMA_B5_REPO` names a
//! capability set this host (ABI 1.1) admits: the A4.4 snapshot
//! (`controller-migration/artifacts` `29636873b`, core contract minor 1).
//! The real outcomes go to `target/tmp/b5/real-core-*.json`, one file per
//! included suite.
#![allow(dead_code, clippy::duplicate_mod)]

#[path = "../../ozma-capability/tests/b5_bus.rs"]
mod b5_bus;
#[path = "../../ozma-capability/tests/b5_edges.rs"]
mod b5_edges;
#[path = "../../ozma-capability/tests/b5_set.rs"]
mod b5_set;

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use ozma_capability::host::{CoreCall, CoreService, Host};
use ozma_capability::FaultError;
use ozma_controller::core_service::{ControllerCore, CoreParts};
use serde_json::Value;

/// The core, attached to its host on first use.
struct Lazy {
    core: Arc<ControllerCore>,
    host: Arc<OnceLock<Host>>,
    attached: OnceLock<()>,
}

#[async_trait]
impl CoreService for Lazy {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        if let Some(h) = self.host.get() {
            self.attached.get_or_init(|| self.core.attach(h));
        }
        self.core.call(call).await
    }
}

/// An integrated core over a fresh state directory (no node gateway).
pub fn real_core(host: Arc<OnceLock<Host>>) -> Arc<dyn CoreService> {
    let dir = tempfile::tempdir().unwrap().keep();
    let ctl = dir.join("ctl");
    let state = dir.join("state");
    std::fs::create_dir_all(&ctl).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let paths = ozma_controller_keystore::KeyPaths::for_controller(&ctl);
    let master = paths.load_master_key(true).unwrap();
    let (reg, _, _) = ozma_controller_keystore::registry::create_for_tests(&master).unwrap();
    ozma_controller_keystore::fsio::write_private(&paths.registry, serde_json::to_string_pretty(&reg).unwrap().as_bytes()).unwrap();
    let setup = ozma_controller::core_auth::setup(ozma_controller::core_auth::SetupPaths {
        controller_dir: &ctl,
        state_dir: &state,
        legacy_plain_tokens: false,
        host: host.clone(),
    })
    .unwrap();
    let nodes = ozma_controller::node_gateway::NodeAccess::new(setup.nodes.registry.clone(), host.clone()).unwrap();
    let core = ControllerCore::build(CoreParts {
        setup: &setup,
        host: host.clone(),
        state_dir: &state,
        controller_dir: &ctl,
        plan_settings: BTreeMap::new(),
        plan_leases: BTreeMap::new(),
        nodes,
        api_port: Some(7380),
        host_routes: BTreeMap::new(),
    })
    .unwrap();
    // The setup's state lives as long as the test binary.
    Box::leak(Box::new(setup));
    Arc::new(Lazy {
        core,
        host,
        attached: OnceLock::new(),
    })
}

