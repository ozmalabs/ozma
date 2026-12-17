// SPDX-License-Identifier: MIT
//! Target-neutral Ozma local broker request contracts.
//!
//! This crate defines only wire values and handler interfaces. It does not
//! authenticate peers, validate app grants, or select a transport/provider.

#![forbid(unsafe_code)]

use serde::{de, Deserialize, Deserializer, Serialize};
use serde_json::{Map, Number, Value};

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_FRAME_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerCredentials {
    pub pid: u32,
    pub uid: u32,
    pub gid: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Health,
    StatusRead,
    MappingBootstrap,
    WorkloadSubmit,
    WorkloadGet,
    WorkloadStop,
    MeshWorkloadSubmit,
    MeshWorkloadGet,
    MeshWorkloadStop,
    SettingsGet,
    SettingsPut,
    GenerationManagementReconcile,
    GenerationManagementInspect,
    GenerationManagementCancel,
    GenerationManagementRelease,
    OzmaFsGet,
    OzmaFsPut,
    OzmaFsOpen,
    OzmaFsRead,
    OzmaFsRenew,
    OzmaFsRelease,
    OzmaFsSnapshot,
    OzmaFsCommittedFeed,
    OzmaFsIndexQuery,
    OzmaFsObserve,
    OzmaFsWarm,
    OzmaFsResidencyRead,
    OzmaFsResidencyRelease,
    OzmaFsResidencyRenew,
    OzmaFsHttpOpen,
    OzmaFsHttpSearch,
    OzmaFsEntryLookup,
    OzmaFsEntryFeed,
    OzmaFsEntrySnapshot,
    OzmaLogAppend,
    /// Sequence-checked append. Its payload includes the stream's expected
    /// previous sequence so stale retries cannot append twice after their
    /// receipt has been compacted.
    OzmaLogAppendSequenced,
    /// Read the current append sequence for an append-authorized stream.
    OzmaLogHead,
    OzmaLogTail,
    OzmaLogExport,
    OzmaFsSessionOpen,
    OzmaFsSessionJoin,
    OzmaFsSessionPropose,
    OzmaFsSessionObserve,
    OzmaFsSessionObservePayloads,
    OzmaFsSessionRevoke,
    OzmaFsSessionClose,
}

/// The key serde_json (`arbitrary_precision`) uses to pass a number's exact
/// text through `deserialize_any` as a one-entry map.
const NUMBER_TOKEN: &str = "$serde_json::private::Number";

/// JSON payload that rejects duplicate object keys at every depth. Request
/// handlers still validate operation-specific shape and size constraints.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(transparent)]
pub struct StrictJson(pub Value);

impl<'de> Deserialize<'de> for StrictJson {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct StrictJsonVisitor;

        impl<'de> de::Visitor<'de> for StrictJsonVisitor {
            type Value = StrictJson;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("JSON without duplicate object keys")
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::Bool(value)))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::Number(Number::from(value))))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::Number(Number::from(value))))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Number::from_f64(value)
                    .map(Value::Number)
                    .map(StrictJson)
                    .ok_or_else(|| E::custom("invalid JSON number"))
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::String(value.to_owned())))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::String(value)))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::Null))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::Null))
            }

            fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
            where
                A: de::SeqAccess<'de>,
            {
                let mut values = Vec::new();
                while let Some(value) = sequence.next_element::<StrictJson>()? {
                    values.push(value.0);
                }
                Ok(StrictJson(Value::Array(values)))
            }

            fn visit_map<A>(self, mut object: A) -> Result<Self::Value, A::Error>
            where
                A: de::MapAccess<'de>,
            {
                let mut values = Map::new();
                let Some(first) = object.next_key::<String>()? else {
                    return Ok(StrictJson(Value::Object(values)));
                };
                // With serde_json `arbitrary_precision` a number arrives as a
                // one-entry map holding its exact text under this private key.
                if first == NUMBER_TOKEN {
                    let text: String = object.next_value()?;
                    let number = text
                        .parse::<Number>()
                        .map_err(|_| de::Error::custom("invalid JSON number"))?;
                    return Ok(StrictJson(Value::Number(number)));
                }
                let value: StrictJson = object.next_value()?;
                values.insert(first, value.0);
                while let Some((key, value)) = object.next_entry::<String, StrictJson>()? {
                    if values.contains_key(&key) {
                        return Err(de::Error::custom("duplicate JSON object key"));
                    }
                    values.insert(key, value.0);
                }
                Ok(StrictJson(Value::Object(values)))
            }
        }

        deserializer.deserialize_any(StrictJsonVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrokerRequest {
    pub protocol_version: u16,
    pub request_id: String,
    pub operation: Operation,
    pub payload: StrictJson,
}

impl BrokerRequest {
    pub fn validate(&self) -> Result<(), BrokerFault> {
        if self.protocol_version != PROTOCOL_VERSION
            || self.request_id.is_empty()
            || self.request_id.len() > 128
            || !self
                .request_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        {
            return Err(BrokerFault::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrokerFault {
    InvalidRequest,
    Denied,
    Unsupported,
    Conflict,
    NotFound,
    ResourceExhausted,
    Unavailable,
    BackendUnavailable,
    Uncertain,
}

/// Authority supplied by a policy component after examining peer credentials
/// and the request. Keep app/session identity out of request payloads.
pub trait RequestAuthorizer {
    type Context;

    /// Check peer eligibility before reading a request frame. Implementations
    /// must still authorize the operation after parsing it.
    fn preflight(&mut self, _peer: PeerCredentials) -> Result<(), BrokerFault> {
        Ok(())
    }

    fn authorize(
        &mut self,
        peer: PeerCredentials,
        request: &BrokerRequest,
    ) -> Result<Self::Context, BrokerFault>;
}

pub trait RequestHandler<C> {
    fn handle(&mut self, context: &C, request: &BrokerRequest) -> Result<Value, BrokerFault>;
}

/// Authorized per-request context shared by host adapters and broker handlers.
/// The authority must populate this only after validating the session binding
/// and intersecting the session grants with local policy. The context binds the
/// grants to one request ID and operation so it cannot be reused for a
/// different dispatch.
#[derive(Debug, Clone, PartialEq)]
pub struct AuthorizedRequestContext<C> {
    session: C,
    request: BrokerRequest,
    operation_grants: Vec<Operation>,
    capability_grants: Vec<String>,
}

impl<C> AuthorizedRequestContext<C> {
    pub fn authorize(
        session: C,
        request: &BrokerRequest,
        operation_grants: impl IntoIterator<Item = Operation>,
        capability_grants: impl IntoIterator<Item = String>,
    ) -> Result<Self, BrokerFault> {
        request.validate()?;
        let operation_grants: Vec<_> = operation_grants.into_iter().collect();
        let capability_grants: Vec<_> = capability_grants.into_iter().collect();
        if !operation_grants.contains(&request.operation)
            || (requires_private_settings_capability(request.operation)
                && !capability_grants
                    .iter()
                    .any(|grant| grant == PRIVATE_SETTINGS_CAPABILITY))
        {
            return Err(BrokerFault::Denied);
        }
        Ok(Self {
            session,
            request: request.clone(),
            operation_grants,
            capability_grants,
        })
    }

    pub fn authorize_request(&self, request: &BrokerRequest) -> Result<(), BrokerFault> {
        request.validate()?;
        if request != &self.request
            || !self.operation_grants.contains(&request.operation)
            || (requires_private_settings_capability(request.operation)
                && !self
                    .capability_grants
                    .iter()
                    .any(|grant| grant == PRIVATE_SETTINGS_CAPABILITY))
        {
            return Err(BrokerFault::Denied);
        }
        Ok(())
    }

    pub fn session(&self) -> &C {
        &self.session
    }

    pub fn capability_grants(&self) -> &[String] {
        &self.capability_grants
    }

    pub fn operation_grants(&self) -> &[Operation] {
        &self.operation_grants
    }
}

const PRIVATE_SETTINGS_CAPABILITY: &str = "org.ozma.app.settings.private";

fn requires_private_settings_capability(operation: Operation) -> bool {
    matches!(operation, Operation::SettingsGet | Operation::SettingsPut)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strict_json_rejects_duplicate_keys_recursively() {
        assert!(serde_json::from_str::<StrictJson>(r#"{"outer":{"x":1,"x":2}}"#).is_err());
    }

    #[test]
    fn broker_request_keeps_wire_shape_and_validation() {
        let request = BrokerRequest {
            protocol_version: PROTOCOL_VERSION,
            request_id: "settings-put-1".into(),
            operation: Operation::SettingsPut,
            payload: StrictJson(json!({"key":"theme","value":"dark"})),
        };
        request.validate().unwrap();
        let encoded = serde_json::to_value(&request).unwrap();
        assert_eq!(encoded["operation"], "settings_put");
        assert_eq!(
            serde_json::from_value::<BrokerRequest>(encoded).unwrap(),
            request
        );
    }

    #[test]
    fn invalid_request_id_and_version_are_rejected() {
        let mut request = BrokerRequest {
            protocol_version: PROTOCOL_VERSION,
            request_id: "request/with/slash".into(),
            operation: Operation::SettingsGet,
            payload: StrictJson(json!({"key":"theme"})),
        };
        assert_eq!(request.validate(), Err(BrokerFault::InvalidRequest));
        request.request_id = "ok".into();
        request.protocol_version += 1;
        assert_eq!(request.validate(), Err(BrokerFault::InvalidRequest));
    }

    #[test]
    fn authorized_context_preserves_grants_and_binds_complete_request() {
        let request = BrokerRequest {
            protocol_version: PROTOCOL_VERSION,
            request_id: "settings-read-1".into(),
            operation: Operation::SettingsGet,
            payload: StrictJson(json!({"key":"theme"})),
        };
        let operations = [Operation::SettingsGet, Operation::SettingsPut];
        let capabilities = [
            "org.ozma.app.settings.private".to_owned(),
            "org.ozma.status.read".to_owned(),
        ];
        let context = AuthorizedRequestContext::authorize(
            "trusted-session",
            &request,
            operations.iter().copied(),
            capabilities.clone(),
        )
        .unwrap();
        assert_eq!(*context.session(), "trusted-session");
        assert_eq!(context.operation_grants(), &operations);
        assert_eq!(context.capability_grants(), &capabilities);
        assert_eq!(context.authorize_request(&request), Ok(()));

        let mut altered_payload = request.clone();
        altered_payload.payload = StrictJson(json!({"key":"another-setting"}));
        assert_eq!(
            context.authorize_request(&altered_payload),
            Err(BrokerFault::Denied)
        );
        let denied = AuthorizedRequestContext::authorize(
            "trusted-session",
            &request,
            [Operation::SettingsPut],
            ["org.ozma.app.settings.private".to_owned()],
        );
        assert!(matches!(denied, Err(BrokerFault::Denied)));
    }
}

#[cfg(test)]
mod strict_json_numbers {
    use super::*;

    /// Numbers come back as numbers with and without serde_json
    /// `arbitrary_precision` (run `cargo test --features arbitrary_precision`
    /// for the other build): 1.5 and 2^70 always; 1e400 is exact with the
    /// feature and refused (not representable as f64) without it.
    #[test]
    fn numbers_round_trip() {
        let exact = serde_json::from_str::<Value>("1e400").is_ok();
        for text in ["1.5", "1180591620717411303424", "1e400", "[1.5,{\"n\":-2}]"] {
            let parsed = serde_json::from_str::<StrictJson>(text);
            if text == "1e400" && !exact {
                assert!(parsed.is_err(), "{text}");
                continue;
            }
            let v = parsed.unwrap_or_else(|e| panic!("{text}: {e}")).0;
            assert!(!v.to_string().contains("private"), "{text}: {v}");
            assert_eq!(v, serde_json::from_str::<Value>(text).unwrap(), "{text}");
            if exact && text != "1e400" {
                assert_eq!(v.to_string(), text, "exact text kept");
            }
        }
        let big = serde_json::from_str::<StrictJson>("1180591620717411303424")
            .unwrap()
            .0;
        assert!(big.is_number());
        assert!(serde_json::from_str::<StrictJson>(r#"{"a":1,"a":2}"#).is_err());
        assert!(
            serde_json::from_str::<StrictJson>(r#"{"$serde_json::private::Number":1}"#).is_err()
                || !exact
        );
    }
}
