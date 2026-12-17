// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Provider-neutral Zigbee IR envelope.
//!
//! This first implementation preserves provider-native state losslessly; it
//! does not claim to parse or operate any Zigbee provider.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read;

pub mod ziggurat_client;

/// ZHA/zigpy provider adapter for exported native state files. The export is
/// retained whole as opaque state, so newer/unknown ZHA fields survive.
pub mod zha {
    use super::*;

    pub const PROVIDER_ID: &str = "home-assistant-zha";
    pub const DIALECT: &str = "zigpy-network-export";

    /// Capture a ZHA/zigpy JSON export without interpreting or dropping fields.
    pub fn capture_json(bytes: &[u8], version: impl Into<String>) -> Result<ZigbeeIr, ZhaError> {
        let native_state = serde_json::from_slice(bytes).map_err(ZhaError::Json)?;
        Ok(ZigbeeIr::new(
            ProviderProfile {
                id: PROVIDER_ID.into(),
                dialect: DIALECT.into(),
                version: version.into(),
            },
            native_state,
        ))
    }

    /// Stream a ZHA export into an IR. The explicit cap avoids unbounded reads
    /// when the source is a remote/provider-controlled stream.
    pub fn capture<R: Read>(
        reader: R,
        version: impl Into<String>,
        max_bytes: usize,
    ) -> Result<ZigbeeIr, ZhaError> {
        let mut bytes = Vec::new();
        reader
            .take(max_bytes.saturating_add(1) as u64)
            .read_to_end(&mut bytes)
            .map_err(ZhaError::Io)?;
        if bytes.len() > max_bytes {
            return Err(ZhaError::TooLarge { max_bytes });
        }
        capture_json(&bytes, version)
    }

    /// Reproduce a captured ZHA export from IR alone. This is an exact JSON
    /// value round trip, not a claim of importing it into a live HA instance.
    pub fn export_json(ir: &ZigbeeIr, target: &ProviderProfile) -> Result<Vec<u8>, ZhaError> {
        ir.ensure_same_provider(target)
            .map_err(ZhaError::Validation)?;
        ir.ensure_complete_for_migration()
            .map_err(ZhaError::Validation)?;
        serde_json::to_vec(&ir.native_state).map_err(ZhaError::Json)
    }
}

/// Native Ozma coordinator provider identity and serialized-state boundary.
/// The Ziggurat execution backend is not wired in this crate yet; opaque
/// state allows the IR contract to be established without claiming that a
/// coordinator backup is already available.
pub mod native {
    use super::*;

    pub const PROVIDER_ID: &str = "ozma-native-zigbee";
    pub const DIALECT: &str = "ziggurat-state";

    pub fn profile(version: impl Into<String>) -> ProviderProfile {
        ProviderProfile {
            id: PROVIDER_ID.into(),
            dialect: DIALECT.into(),
            version: version.into(),
        }
    }

    /// Construct an IR envelope from a serialized native-provider snapshot.
    /// Callers must only supply a complete snapshot; lifecycle and persistence
    /// guarantees are intentionally deferred until the runtime backend exists.
    pub fn capture_snapshot(snapshot: Value, version: impl Into<String>) -> ZigbeeIr {
        ZigbeeIr::new(profile(version), snapshot)
    }

    /// Recover the opaque snapshot only for the same native dialect/version.
    pub fn restore_snapshot(
        ir: &ZigbeeIr,
        target: &ProviderProfile,
    ) -> Result<Value, ValidationError> {
        ir.ensure_same_provider(target)?;
        ir.ensure_complete_for_migration()?;
        if target.id != PROVIDER_ID || target.dialect != DIALECT {
            return Err(ValidationError::ProviderMismatch);
        }
        Ok(ir.native_state.clone())
    }
}

/// Capability facts about the current upstream Ziggurat interface, recorded
/// separately from the serialized provider IR. Its server delegates network
/// state persistence to the host client, so Ozma must own the durable store.
pub mod ziggurat {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct BackendAssessment {
        pub upstream_revision: &'static str,
        pub license: &'static str,
        pub interface: &'static str,
        pub host_persistence_required: bool,
        pub zcl_application_layer_included: bool,
    }

    /// Verified against upstream's `dev` manifest, README, and protocol crate
    /// on 2026-12-11. Pin a commit before using this assessment for a build.
    pub const UPSTREAM_ASSESSMENT: BackendAssessment = BackendAssessment {
        upstream_revision: "dev (unpinned; verify before integration)",
        license: "Apache-2.0",
        interface: "binary v2 control protocol over COBS stream or WebSocket",
        host_persistence_required: true,
        zcl_application_layer_included: false,
    };
}

/// Provider-neutral subset of durable network state needed to resume a native
/// coordinator. This is distinct from IR opaque state: secrets are explicit,
/// counters are monotonic obligations, and transient routes are not assumed
/// durable. Storage encryption and access control are supplied by the caller.
pub mod network_state {
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct NetworkState {
        pub format: String,
        pub channel: u8,
        pub update_id: u8,
        pub pan_id: u16,
        pub extended_pan_id: [u8; 8],
        pub network_address: u16,
        pub ieee_address: [u8; 8],
        pub network_key: SecretKey,
        pub network_key_sequence: u8,
        pub network_frame_counter: u32,
        pub aps_frame_counter: u32,
        pub trust_center_link_key: SecretKey,
        #[serde(default)]
        pub device_link_keys: Vec<DeviceLinkKey>,
        #[serde(default)]
        pub children: Vec<Child>,
    }

    /// Explicit key wrapper prevents key bytes from being confused with
    /// ordinary metadata. Debug output is redacted.
    #[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(transparent)]
    pub struct SecretKey(pub [u8; 16]);

    impl std::fmt::Debug for SecretKey {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("SecretKey([REDACTED])")
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct DeviceLinkKey {
        pub ieee_address: [u8; 8],
        pub key: SecretKey,
        pub rx_frame_counter: u32,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct Child {
        pub ieee_address: [u8; 8],
        pub network_address: u16,
        pub end_device: bool,
        pub receiver_on_when_idle: bool,
        pub timeout_seconds: Option<u32>,
    }

    impl NetworkState {
        pub const FORMAT: &'static str = "org.ozma.zigbee-network-state/1";

        pub fn validate(&self) -> Result<(), StateError> {
            if self.format != Self::FORMAT {
                return Err(StateError::UnsupportedFormat(self.format.clone()));
            }
            if !(11..=26).contains(&self.channel) {
                return Err(StateError::InvalidChannel(self.channel));
            }
            let mut key_ids = std::collections::BTreeSet::new();
            if self
                .device_link_keys
                .iter()
                .any(|entry| !key_ids.insert(entry.ieee_address))
            {
                return Err(StateError::DuplicateDeviceKey);
            }
            let mut child_ids = std::collections::BTreeSet::new();
            if self
                .children
                .iter()
                .any(|entry| !child_ids.insert(entry.ieee_address))
            {
                return Err(StateError::DuplicateChild);
            }
            Ok(())
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
    pub enum StateError {
        #[error("unsupported network-state format: {0}")]
        UnsupportedFormat(String),
        #[error("invalid 2.4 GHz Zigbee channel: {0}")]
        InvalidChannel(u8),
        #[error("duplicate per-device link key")]
        DuplicateDeviceKey,
        #[error("duplicate child device")]
        DuplicateChild,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ZhaError {
    #[error("invalid ZHA export JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("failed to read ZHA export: {0}")]
    Io(#[from] std::io::Error),
    #[error("ZHA export exceeds configured limit of {max_bytes} bytes")]
    TooLarge { max_bytes: usize },
    #[error(transparent)]
    Validation(#[from] ValidationError),
}

/// Serialized state captured from one Zigbee provider/profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZigbeeIr {
    pub schema: String,
    pub provider: ProviderProfile,
    /// Timestamp string supplied by the provider adapter; not generated from
    /// a local clock so imports remain deterministic and replayable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_at: Option<String>,
    /// Provider-native state, retained without interpretation for round trips.
    pub native_state: Value,
    /// Optional normalized view; never substitutes for `native_state`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized: Option<Value>,
    /// Declare whether native state contains secrets and whether they were
    /// redacted. A redacted document cannot be treated as a migration backup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<SecurityDeclaration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityDeclaration {
    pub contains_secrets: bool,
    pub redacted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protection: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderProfile {
    pub id: String,
    pub dialect: String,
    pub version: String,
}

impl ZigbeeIr {
    pub const SCHEMA: &'static str = "org.ozma.zigbee-ir/1";

    pub fn new(provider: ProviderProfile, native_state: Value) -> Self {
        Self {
            schema: Self::SCHEMA.to_owned(),
            provider,
            captured_at: None,
            native_state,
            normalized: None,
            security: None,
            provenance: None,
        }
    }

    /// Validate the envelope before accepting it for provider-specific work.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.schema != Self::SCHEMA {
            return Err(ValidationError::UnsupportedSchema(self.schema.clone()));
        }
        for (field, value) in [
            ("provider.id", &self.provider.id),
            ("provider.dialect", &self.provider.dialect),
            ("provider.version", &self.provider.version),
        ] {
            if value.trim().is_empty() {
                return Err(ValidationError::EmptyField(field));
            }
        }
        Ok(())
    }

    /// Provider identity is part of the fidelity boundary: cross-provider
    /// apply must use an explicit translator, never this same-provider path.
    pub fn ensure_same_provider(&self, target: &ProviderProfile) -> Result<(), ValidationError> {
        self.validate()?;
        if &self.provider != target {
            return Err(ValidationError::ProviderMismatch);
        }
        Ok(())
    }

    pub fn ensure_complete_for_migration(&self) -> Result<(), ValidationError> {
        self.validate()?;
        if self
            .security
            .as_ref()
            .is_some_and(|security| security.redacted)
        {
            return Err(ValidationError::RedactedState);
        }
        Ok(())
    }
}

/// Result of assessing whether understood source facts can be represented by a
/// target profile. Opaque native state is retained in IR but is never assumed
/// portable across providers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatibilityReport {
    pub source: ProviderProfile,
    pub target: ProviderProfile,
    pub transferable: Vec<String>,
    pub unsupported: Vec<String>,
    pub requires_rejoin: bool,
    pub destructive_operations: Vec<String>,
}

impl CompatibilityReport {
    pub fn is_clean(&self) -> bool {
        self.unsupported.is_empty()
            && !self.requires_rejoin
            && self.destructive_operations.is_empty()
    }

    /// A dry-run gate. Applying any transfer with known unsupported facts or
    /// required destructive steps needs a separate, explicit policy decision.
    pub fn ensure_applicable(&self) -> Result<(), ApplyGateError> {
        if self.is_clean() {
            Ok(())
        } else {
            Err(ApplyGateError::ReviewRequired)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ApplyGateError {
    #[error("compatibility report requires explicit review before apply")]
    ReviewRequired,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    #[error("unsupported Zigbee IR schema: {0}")]
    UnsupportedSchema(String),
    #[error("required field is empty: {0}")]
    EmptyField(&'static str),
    #[error("provider profile mismatch; explicit translation is required")]
    ProviderMismatch,
    #[error("redacted Zigbee state cannot be used for migration")]
    RedactedState,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn profile() -> ProviderProfile {
        ProviderProfile {
            id: "zha".into(),
            dialect: "zigpy".into(),
            version: "test-version".into(),
        }
    }

    #[test]
    fn serialized_ir_round_trip_preserves_opaque_provider_state() {
        let mut ir = ZigbeeIr::new(
            profile(),
            json!({
                "unknown_extension": {"bytes": [0, 1, 255]},
                "network": {"opaque": true}
            }),
        );
        ir.normalized = Some(json!({"device_count": 0}));
        let encoded = serde_json::to_vec(&ir).unwrap();
        let restored: ZigbeeIr = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(restored, ir);
        restored.ensure_same_provider(&profile()).unwrap();
    }

    #[test]
    fn different_provider_requires_explicit_translation() {
        let ir = ZigbeeIr::new(profile(), json!({}));
        let target = ProviderProfile {
            id: "ziggurat".into(),
            ..profile()
        };
        assert_eq!(
            ir.ensure_same_provider(&target),
            Err(ValidationError::ProviderMismatch)
        );
    }

    #[test]
    fn zha_capture_export_preserves_native_json_and_rejects_other_provider() {
        let source =
            br#"{"version":1,"network_info":{"channel":15},"future_extension":{"x":[1,2]}}"#;
        let mut ir = zha::capture_json(source, "zigpy-test").unwrap();
        ir.security = Some(SecurityDeclaration {
            contains_secrets: true,
            redacted: false,
            protection: Some("caller-encrypted".into()),
        });
        let target = ir.provider.clone();
        let exported: Value =
            serde_json::from_slice(&zha::export_json(&ir, &target).unwrap()).unwrap();
        assert_eq!(exported, serde_json::from_slice::<Value>(source).unwrap());
        let other = ProviderProfile {
            id: "ozma-ziggurat".into(),
            ..target
        };
        assert!(matches!(
            zha::export_json(&ir, &other),
            Err(ZhaError::Validation(ValidationError::ProviderMismatch))
        ));
    }

    #[test]
    fn redacted_ir_is_valid_for_inspection_but_rejected_for_export() {
        let mut ir = zha::capture_json(br#"{"network":{}}"#, "test").unwrap();
        ir.security = Some(SecurityDeclaration {
            contains_secrets: true,
            redacted: true,
            protection: None,
        });
        assert!(ir.validate().is_ok());
        assert!(matches!(
            zha::export_json(&ir, &ir.provider),
            Err(ZhaError::Validation(ValidationError::RedactedState))
        ));
        let native = native::capture_snapshot(serde_json::json!({"network":{}}), "r1");
        let mut redacted = native;
        redacted.security = ir.security;
        assert_eq!(
            native::restore_snapshot(&redacted, &native::profile("r1")),
            Err(ValidationError::RedactedState)
        );
    }

    #[test]
    fn zha_capture_enforces_input_limit() {
        assert!(matches!(
            zha::capture(&b"{}"[..], "v", 1),
            Err(ZhaError::TooLarge { max_bytes: 1 })
        ));
    }

    #[test]
    fn native_snapshot_round_trip_is_provider_and_version_scoped() {
        let snapshot = json!({"network": {"key": "opaque", "frame_counter": 123}});
        let ir = native::capture_snapshot(snapshot.clone(), "backend-revision-1");
        let encoded = serde_json::to_vec(&ir).unwrap();
        let decoded: ZigbeeIr = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(
            native::restore_snapshot(&decoded, &native::profile("backend-revision-1")).unwrap(),
            snapshot
        );
        assert_eq!(
            native::restore_snapshot(&decoded, &native::profile("backend-revision-2")),
            Err(ValidationError::ProviderMismatch)
        );
    }

    #[test]
    fn upstream_backend_assessment_records_integration_constraints() {
        let assessment = ziggurat::UPSTREAM_ASSESSMENT;
        assert_eq!(assessment.license, "Apache-2.0");
        assert!(assessment.host_persistence_required);
        assert!(!assessment.zcl_application_layer_included);
    }

    #[test]
    fn compatibility_report_blocks_unreviewed_loss_and_rejoin() {
        let report = CompatibilityReport {
            source: profile(),
            target: ProviderProfile {
                id: "ozma-native-zigbee".into(),
                dialect: "ziggurat-state".into(),
                version: "r1".into(),
            },
            transferable: vec!["network.identity".into()],
            unsupported: vec!["vendor.quirk_state".into()],
            requires_rejoin: true,
            destructive_operations: vec!["replace_coordinator_state".into()],
        };
        assert_eq!(
            report.ensure_applicable(),
            Err(ApplyGateError::ReviewRequired)
        );
        let clean = CompatibilityReport {
            unsupported: vec![],
            requires_rejoin: false,
            destructive_operations: vec![],
            ..report
        };
        assert!(clean.ensure_applicable().is_ok());
    }

    #[test]
    fn durable_network_state_round_trips_and_redacts_keys_in_debug() {
        use network_state::*;
        let state = NetworkState {
            format: NetworkState::FORMAT.into(),
            channel: 15,
            update_id: 2,
            pan_id: 0x1234,
            extended_pan_id: [1; 8],
            network_address: 0,
            ieee_address: [2; 8],
            network_key: SecretKey([0xAA; 16]),
            network_key_sequence: 1,
            network_frame_counter: 42,
            aps_frame_counter: 9,
            trust_center_link_key: SecretKey([0xBB; 16]),
            device_link_keys: vec![DeviceLinkKey {
                ieee_address: [3; 8],
                key: SecretKey([0xCC; 16]),
                rx_frame_counter: 7,
            }],
            children: vec![Child {
                ieee_address: [4; 8],
                network_address: 5,
                end_device: true,
                receiver_on_when_idle: false,
                timeout_seconds: Some(300),
            }],
        };
        state.validate().unwrap();
        let bytes = serde_json::to_vec(&state).unwrap();
        let decoded: NetworkState = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(decoded, state);
        assert!(!format!("{state:?}").contains("AA"));
    }
}
