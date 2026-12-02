// SPDX-License-Identifier: AGPL-3.0-only
//! Transport-independent framing for the fixed controller service RPC v1.
//!
//! This module parses and serializes only bounded JSON request/response
//! envelopes. It does not create a channel, authorize a Connect grant, or
//! perform controller operations.

use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

pub const SERVICE_RPC_CONTRACT_VERSION: u8 = 1;
pub const MAX_SERVICE_RPC_REQUEST_BYTES: usize = 8 * 1024;
pub const MAX_SERVICE_RPC_RESPONSE_BYTES: usize = 64 * 1024;
pub const MAX_SERVICE_RPC_NODE_SUMMARIES: usize = 100;

/// A protocol error deliberately omits the rejected body and serde details.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceRpcFrameError {
    RequestTooLarge,
    ResponseTooLarge,
    InvalidRequest,
    InvalidResponse,
    RequestResponseMismatch,
}

impl std::fmt::Display for ServiceRpcFrameError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::RequestTooLarge => "service RPC request exceeds the frame limit",
            Self::ResponseTooLarge => "service RPC response exceeds the frame limit",
            Self::InvalidRequest => "service RPC request is invalid",
            Self::InvalidResponse => "service RPC response is invalid",
            Self::RequestResponseMismatch => "service RPC response does not match its request",
        })
    }
}

impl std::error::Error for ServiceRpcFrameError {}

/// The only operations admitted by the first service RPC contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServiceRpcOperation {
    #[serde(rename = "controller.summary")]
    ControllerSummary,
    #[serde(rename = "nodes.list")]
    NodesList,
    #[serde(rename = "nodes.get_status")]
    NodeGetStatus,
    #[serde(rename = "auth.login")]
    AuthLogin,
}

/// Stable public failure categories. The wire contract deliberately carries
/// no free-form message, controller response body, or internal error detail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServiceRpcErrorCode {
    #[serde(rename = "invalid_request")]
    InvalidRequest,
    #[serde(rename = "unauthenticated")]
    Unauthenticated,
    #[serde(rename = "forbidden")]
    Forbidden,
    #[serde(rename = "not_found")]
    NotFound,
    #[serde(rename = "unavailable")]
    Unavailable,
    #[serde(rename = "rate_limited")]
    RateLimited,
    #[serde(rename = "internal")]
    Internal,
}

/// Strict client request envelope. Use the constructors or `from_frame` so
/// validation cannot be skipped before serialization.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceRpcRequest {
    contract_version: u8,
    request_id: String,
    operation: ServiceRpcOperation,
    #[serde(skip_serializing_if = "Option::is_none")]
    node_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    password: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawServiceRpcRequest {
    contract_version: u8,
    request_id: String,
    operation: ServiceRpcOperation,
    #[serde(default)]
    node_id: Option<String>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<String>,
}

impl Drop for RawServiceRpcRequest {
    fn drop(&mut self) {
        if let Some(password) = &mut self.password {
            password.zeroize();
        }
    }
}

impl Drop for ServiceRpcRequest {
    fn drop(&mut self) {
        if let Some(password) = &mut self.password {
            password.zeroize();
        }
    }
}

impl std::fmt::Debug for ServiceRpcRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ServiceRpcRequest")
            .field("contract_version", &self.contract_version)
            .field("request_id", &self.request_id)
            .field("operation", &self.operation)
            .field("node_id", &self.node_id)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl ServiceRpcRequest {
    pub fn controller_summary(request_id: impl Into<String>) -> Result<Self, ServiceRpcFrameError> {
        Self::new(request_id, ServiceRpcOperation::ControllerSummary, None)
    }

    pub fn nodes_list(request_id: impl Into<String>) -> Result<Self, ServiceRpcFrameError> {
        Self::new(request_id, ServiceRpcOperation::NodesList, None)
    }

    pub fn node_get_status(
        request_id: impl Into<String>,
        node_id: impl Into<String>,
    ) -> Result<Self, ServiceRpcFrameError> {
        Self::new(
            request_id,
            ServiceRpcOperation::NodeGetStatus,
            Some(node_id.into()),
        )
    }

    pub fn auth_login(
        request_id: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Result<Self, ServiceRpcFrameError> {
        let request = Self {
            contract_version: SERVICE_RPC_CONTRACT_VERSION,
            request_id: request_id.into(),
            operation: ServiceRpcOperation::AuthLogin,
            node_id: None,
            username: Some(username.into()),
            password: Some(password.into()),
        };
        request.validate()?;
        Ok(request)
    }

    fn new(
        request_id: impl Into<String>,
        operation: ServiceRpcOperation,
        node_id: Option<String>,
    ) -> Result<Self, ServiceRpcFrameError> {
        let request = Self {
            contract_version: SERVICE_RPC_CONTRACT_VERSION,
            request_id: request_id.into(),
            operation,
            node_id,
            username: None,
            password: None,
        };
        request.validate()?;
        Ok(request)
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    pub fn operation(&self) -> ServiceRpcOperation {
        self.operation
    }

    pub fn node_id(&self) -> Option<&str> {
        self.node_id.as_deref()
    }

    pub fn username(&self) -> Option<&str> {
        self.username.as_deref()
    }

    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }

    pub fn to_frame(&self) -> Result<Vec<u8>, ServiceRpcFrameError> {
        self.validate()?;
        let mut frame =
            serde_json::to_vec(self).map_err(|_| ServiceRpcFrameError::InvalidRequest)?;
        if frame.len() > MAX_SERVICE_RPC_REQUEST_BYTES {
            frame.zeroize();
            return Err(ServiceRpcFrameError::RequestTooLarge);
        }
        Ok(frame)
    }

    pub fn from_frame(frame: &[u8]) -> Result<Self, ServiceRpcFrameError> {
        if frame.len() > MAX_SERVICE_RPC_REQUEST_BYTES {
            return Err(ServiceRpcFrameError::RequestTooLarge);
        }
        let raw: RawServiceRpcRequest =
            serde_json::from_slice(frame).map_err(|_| ServiceRpcFrameError::InvalidRequest)?;
        let request = Self {
            contract_version: raw.contract_version,
            request_id: raw.request_id.clone(),
            operation: raw.operation,
            node_id: raw.node_id.clone(),
            username: raw.username.clone(),
            password: raw.password.clone(),
        };
        request.validate()?;
        Ok(request)
    }

    fn validate(&self) -> Result<(), ServiceRpcFrameError> {
        if self.contract_version != SERVICE_RPC_CONTRACT_VERSION
            || !valid_request_id(&self.request_id)
        {
            return Err(ServiceRpcFrameError::InvalidRequest);
        }

        match (
            self.operation,
            self.node_id.as_deref(),
            self.username.as_deref(),
            self.password.as_deref(),
        ) {
            (ServiceRpcOperation::NodeGetStatus, Some(node_id), None, None)
                if valid_node_id(node_id) =>
            {
                Ok(())
            }
            (
                ServiceRpcOperation::ControllerSummary | ServiceRpcOperation::NodesList,
                None,
                None,
                None,
            ) => Ok(()),
            (ServiceRpcOperation::AuthLogin, None, Some(username), Some(password))
                if valid_username(username) && valid_password(password) =>
            {
                Ok(())
            }
            _ => Err(ServiceRpcFrameError::InvalidRequest),
        }
    }
}

/// Token-free node facts returned by the controller's read-only RPC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceRpcNodeSummary {
    pub node_id: String,
    pub role: String,
    pub hardware: String,
    pub firmware_version: String,
    pub machine_class: String,
    pub capabilities: Vec<String>,
    pub online: bool,
    pub active: bool,
    pub display_count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceRpcControllerSummary {
    pub node_count: u32,
    pub online_node_count: u32,
    pub active_node_id: Option<String>,
    pub uptime_seconds: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceRpcAuthResult {
    pub authenticated: bool,
}

/// Strict success response envelopes. Failures use the sanitized
/// `ServiceRpcErrorResponse`; adapters must not pass arbitrary controller
/// errors through RPC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", deny_unknown_fields)]
pub enum ServiceRpcResponse {
    #[serde(rename = "controller.summary")]
    ControllerSummary {
        contract_version: u8,
        request_id: String,
        result: ServiceRpcControllerSummary,
    },
    #[serde(rename = "nodes.list")]
    NodesList {
        contract_version: u8,
        request_id: String,
        result: Vec<ServiceRpcNodeSummary>,
        active_node_id: Option<String>,
    },
    #[serde(rename = "nodes.get_status")]
    NodeGetStatus {
        contract_version: u8,
        request_id: String,
        result: ServiceRpcNodeSummary,
    },
    #[serde(rename = "auth.login")]
    AuthLogin {
        contract_version: u8,
        request_id: String,
        result: ServiceRpcAuthResult,
    },
}

impl ServiceRpcResponse {
    pub fn to_frame(&self, request: &ServiceRpcRequest) -> Result<Vec<u8>, ServiceRpcFrameError> {
        self.validate_for(request)?;
        let frame = serde_json::to_vec(self).map_err(|_| ServiceRpcFrameError::InvalidResponse)?;
        if frame.len() > MAX_SERVICE_RPC_RESPONSE_BYTES {
            return Err(ServiceRpcFrameError::ResponseTooLarge);
        }
        Ok(frame)
    }

    pub fn from_frame(
        frame: &[u8],
        request: &ServiceRpcRequest,
    ) -> Result<Self, ServiceRpcFrameError> {
        if frame.len() > MAX_SERVICE_RPC_RESPONSE_BYTES {
            return Err(ServiceRpcFrameError::ResponseTooLarge);
        }
        let response: Self =
            serde_json::from_slice(frame).map_err(|_| ServiceRpcFrameError::InvalidResponse)?;
        response.validate_for(request)?;
        Ok(response)
    }

    fn validate_for(&self, request: &ServiceRpcRequest) -> Result<(), ServiceRpcFrameError> {
        if matches!(self, Self::AuthLogin { result, .. } if !result.authenticated) {
            return Err(ServiceRpcFrameError::InvalidResponse);
        }
        let (contract_version, request_id, operation, node_list_len) = match self {
            Self::ControllerSummary {
                contract_version,
                request_id,
                ..
            } => (
                *contract_version,
                request_id.as_str(),
                ServiceRpcOperation::ControllerSummary,
                None,
            ),
            Self::NodesList {
                contract_version,
                request_id,
                result,
                ..
            } => (
                *contract_version,
                request_id.as_str(),
                ServiceRpcOperation::NodesList,
                Some(result.len()),
            ),
            Self::NodeGetStatus {
                contract_version,
                request_id,
                ..
            } => (
                *contract_version,
                request_id.as_str(),
                ServiceRpcOperation::NodeGetStatus,
                None,
            ),
            Self::AuthLogin {
                contract_version,
                request_id,
                ..
            } => (
                *contract_version,
                request_id.as_str(),
                ServiceRpcOperation::AuthLogin,
                None,
            ),
        };

        if contract_version != SERVICE_RPC_CONTRACT_VERSION
            || !valid_request_id(request_id)
            || request_id != request.request_id
            || operation != request.operation
        {
            return Err(ServiceRpcFrameError::RequestResponseMismatch);
        }
        if node_list_len.is_some_and(|count| count > MAX_SERVICE_RPC_NODE_SUMMARIES) {
            return Err(ServiceRpcFrameError::InvalidResponse);
        }
        Ok(())
    }
}

/// Sanitized failure response for a typed controller-service request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceRpcErrorResponse {
    contract_version: u8,
    request_id: String,
    operation: ServiceRpcOperation,
    error: ServiceRpcErrorBody,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceRpcErrorBody {
    code: ServiceRpcErrorCode,
}

impl ServiceRpcErrorResponse {
    pub fn new(request: &ServiceRpcRequest, code: ServiceRpcErrorCode) -> Self {
        Self {
            contract_version: SERVICE_RPC_CONTRACT_VERSION,
            request_id: request.request_id.clone(),
            operation: request.operation,
            error: ServiceRpcErrorBody { code },
        }
    }

    pub fn code(&self) -> ServiceRpcErrorCode {
        self.error.code
    }

    pub fn to_frame(&self, request: &ServiceRpcRequest) -> Result<Vec<u8>, ServiceRpcFrameError> {
        self.validate_for(request)?;
        let frame = serde_json::to_vec(self).map_err(|_| ServiceRpcFrameError::InvalidResponse)?;
        if frame.len() > MAX_SERVICE_RPC_RESPONSE_BYTES {
            return Err(ServiceRpcFrameError::ResponseTooLarge);
        }
        Ok(frame)
    }

    pub fn from_frame(
        frame: &[u8],
        request: &ServiceRpcRequest,
    ) -> Result<Self, ServiceRpcFrameError> {
        if frame.len() > MAX_SERVICE_RPC_RESPONSE_BYTES {
            return Err(ServiceRpcFrameError::ResponseTooLarge);
        }
        let response: Self =
            serde_json::from_slice(frame).map_err(|_| ServiceRpcFrameError::InvalidResponse)?;
        response.validate_for(request)?;
        Ok(response)
    }

    fn validate_for(&self, request: &ServiceRpcRequest) -> Result<(), ServiceRpcFrameError> {
        if self.contract_version != SERVICE_RPC_CONTRACT_VERSION
            || !valid_request_id(&self.request_id)
            || self.request_id != request.request_id
            || self.operation != request.operation
        {
            return Err(ServiceRpcFrameError::RequestResponseMismatch);
        }
        Ok(())
    }
}

/// A validated success or sanitized failure for one outstanding request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceRpcReply {
    Success(ServiceRpcResponse),
    Error(ServiceRpcErrorResponse),
}

impl ServiceRpcReply {
    pub fn to_frame(&self, request: &ServiceRpcRequest) -> Result<Vec<u8>, ServiceRpcFrameError> {
        match self {
            Self::Success(response) => response.to_frame(request),
            Self::Error(response) => response.to_frame(request),
        }
    }

    pub fn from_frame(
        frame: &[u8],
        request: &ServiceRpcRequest,
    ) -> Result<Self, ServiceRpcFrameError> {
        match ServiceRpcResponse::from_frame(frame, request) {
            Ok(response) => Ok(Self::Success(response)),
            Err(ServiceRpcFrameError::InvalidResponse) => {
                ServiceRpcErrorResponse::from_frame(frame, request).map(Self::Error)
            }
            Err(error) => Err(error),
        }
    }
}

fn valid_request_id(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn valid_username(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && !value
            .chars()
            .any(|character| (character as u32) < 32 || character == '\u{7f}')
}

fn valid_password(value: &str) -> bool {
    (1..=1024).contains(&value.len())
}

fn valid_node_id(value: &str) -> bool {
    let length = value.chars().count();
    (1..=128).contains(&length)
        && !value
            .chars()
            .any(|character| (character as u32) < 32 || character == '\u{7f}')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_node() -> ServiceRpcNodeSummary {
        ServiceRpcNodeSummary {
            node_id: "node-1".to_owned(),
            role: "node".to_owned(),
            hardware: "example".to_owned(),
            firmware_version: "1.0".to_owned(),
            machine_class: "workstation".to_owned(),
            capabilities: vec!["display".to_owned()],
            online: true,
            active: true,
            display_count: 1,
        }
    }

    #[test]
    fn all_three_valid_operations_round_trip() {
        let summary_request = ServiceRpcRequest::controller_summary("sum-1").unwrap();
        let list_request = ServiceRpcRequest::nodes_list("list_1").unwrap();
        let status_request = ServiceRpcRequest::node_get_status("status.1", "node-1").unwrap();

        for request in [&summary_request, &list_request, &status_request] {
            let frame = request.to_frame().unwrap();
            assert_eq!(ServiceRpcRequest::from_frame(&frame).unwrap(), *request);
        }

        let summary = ServiceRpcResponse::ControllerSummary {
            contract_version: SERVICE_RPC_CONTRACT_VERSION,
            request_id: "sum-1".to_owned(),
            result: ServiceRpcControllerSummary {
                node_count: 1,
                online_node_count: 1,
                active_node_id: Some("node-1".to_owned()),
                uptime_seconds: 42,
            },
        };
        let list = ServiceRpcResponse::NodesList {
            contract_version: SERVICE_RPC_CONTRACT_VERSION,
            request_id: "list_1".to_owned(),
            result: vec![sample_node()],
            active_node_id: Some("node-1".to_owned()),
        };
        let status = ServiceRpcResponse::NodeGetStatus {
            contract_version: SERVICE_RPC_CONTRACT_VERSION,
            request_id: "status.1".to_owned(),
            result: sample_node(),
        };
        for (request, response) in [
            (&summary_request, summary),
            (&list_request, list),
            (&status_request, status),
        ] {
            let frame = response.to_frame(request).unwrap();
            assert_eq!(
                ServiceRpcResponse::from_frame(&frame, request).unwrap(),
                response
            );
        }
    }

    #[test]
    fn request_rejects_unknown_fields_and_operations() {
        let unknown_field =
            br#"{"contract_version":1,"request_id":"r1","operation":"nodes.list","extra":true}"#;
        let unknown_operation =
            br#"{"contract_version":1,"request_id":"r1","operation":"nodes.delete"}"#;
        assert_eq!(
            ServiceRpcRequest::from_frame(unknown_field),
            Err(ServiceRpcFrameError::InvalidRequest)
        );
        assert_eq!(
            ServiceRpcRequest::from_frame(unknown_operation),
            Err(ServiceRpcFrameError::InvalidRequest)
        );
    }

    #[test]
    fn request_id_and_node_id_validation_is_strict() {
        for request_id in ["", "bad id", "é", &"x".repeat(65)] {
            assert!(matches!(
                ServiceRpcRequest::controller_summary(request_id),
                Err(ServiceRpcFrameError::InvalidRequest)
            ));
        }
        for node_id in ["", &"x".repeat(129), "bad\nnode", "bad\u{7f}node"] {
            assert!(matches!(
                ServiceRpcRequest::node_get_status("r1", node_id),
                Err(ServiceRpcFrameError::InvalidRequest)
            ));
        }
        assert!(ServiceRpcRequest::node_get_status("r1", "node-1").is_ok());
        assert!(ServiceRpcRequest::controller_summary("x".repeat(64)).is_ok());
        assert!(ServiceRpcRequest::node_get_status("r1", "n".repeat(128)).is_ok());

        let missing_node_id =
            br#"{"contract_version":1,"request_id":"r1","operation":"nodes.get_status"}"#;
        let unexpected_node_id = br#"{"contract_version":1,"request_id":"r1","operation":"nodes.list","node_id":"node-1"}"#;
        let wrong_version = br#"{"contract_version":2,"request_id":"r1","operation":"nodes.list"}"#;
        for frame in [
            missing_node_id.as_slice(),
            unexpected_node_id,
            wrong_version,
        ] {
            assert_eq!(
                ServiceRpcRequest::from_frame(frame),
                Err(ServiceRpcFrameError::InvalidRequest)
            );
        }
    }

    #[test]
    fn response_rejects_unknown_fields_and_request_mismatch() {
        let request = ServiceRpcRequest::nodes_list("expected").unwrap();
        let unknown = br#"{"contract_version":1,"request_id":"expected","operation":"nodes.list","result":[],"active_node_id":null,"extra":1}"#;
        assert_eq!(
            ServiceRpcResponse::from_frame(unknown, &request),
            Err(ServiceRpcFrameError::InvalidResponse)
        );

        let mismatched_id = br#"{"contract_version":1,"request_id":"other","operation":"nodes.list","result":[],"active_node_id":null}"#;
        assert_eq!(
            ServiceRpcResponse::from_frame(mismatched_id, &request),
            Err(ServiceRpcFrameError::RequestResponseMismatch)
        );

        let mismatched_operation = br#"{"contract_version":1,"request_id":"expected","operation":"controller.summary","result":{"node_count":0,"online_node_count":0,"active_node_id":null,"uptime_seconds":1}}"#;
        assert_eq!(
            ServiceRpcResponse::from_frame(mismatched_operation, &request),
            Err(ServiceRpcFrameError::RequestResponseMismatch)
        );
    }

    #[test]
    fn sanitized_error_response_round_trips_and_matches_request() {
        let request = ServiceRpcRequest::node_get_status("status-1", "node-1").unwrap();
        let response = ServiceRpcErrorResponse::new(&request, ServiceRpcErrorCode::Forbidden);
        let frame = response.to_frame(&request).unwrap();
        assert!(frame.len() <= MAX_SERVICE_RPC_RESPONSE_BYTES);
        assert_eq!(
            ServiceRpcErrorResponse::from_frame(&frame, &request).unwrap(),
            response
        );
        assert_eq!(
            ServiceRpcReply::from_frame(&frame, &request).unwrap(),
            ServiceRpcReply::Error(response.clone())
        );
        assert_eq!(response.code(), ServiceRpcErrorCode::Forbidden);

        let other_request = ServiceRpcRequest::nodes_list("status-1").unwrap();
        assert_eq!(
            ServiceRpcErrorResponse::from_frame(&frame, &other_request),
            Err(ServiceRpcFrameError::RequestResponseMismatch)
        );
    }

    #[test]
    fn error_response_rejects_unknown_codes_fields_and_free_form_details() {
        let request = ServiceRpcRequest::nodes_list("list-1").unwrap();
        for frame in [
            br#"{"contract_version":1,"request_id":"list-1","operation":"nodes.list","error":{"code":"secret_backend_failure"}}"#.as_slice(),
            br#"{"contract_version":1,"request_id":"list-1","operation":"nodes.list","error":{"code":"internal","message":"database password leaked"}}"#,
            br#"{"contract_version":1,"request_id":"list-1","operation":"nodes.list","error":{"code":"internal"},"debug":"private"}"#,
        ] {
            assert_eq!(
                ServiceRpcErrorResponse::from_frame(frame, &request),
                Err(ServiceRpcFrameError::InvalidResponse)
            );
        }
    }

    #[test]
    fn oversized_error_frames_are_rejected() {
        let request = ServiceRpcRequest::nodes_list("list-1").unwrap();
        let frame = vec![b' '; MAX_SERVICE_RPC_RESPONSE_BYTES + 1];
        assert_eq!(
            ServiceRpcErrorResponse::from_frame(&frame, &request),
            Err(ServiceRpcFrameError::ResponseTooLarge)
        );
    }

    #[test]
    fn reply_parser_accepts_success_envelopes() {
        let request = ServiceRpcRequest::controller_summary("summary-1").unwrap();
        let response = ServiceRpcResponse::ControllerSummary {
            contract_version: SERVICE_RPC_CONTRACT_VERSION,
            request_id: "summary-1".to_owned(),
            result: ServiceRpcControllerSummary {
                node_count: 0,
                online_node_count: 0,
                active_node_id: None,
                uptime_seconds: 0,
            },
        };
        let frame = response.to_frame(&request).unwrap();
        assert_eq!(
            ServiceRpcReply::from_frame(&frame, &request).unwrap(),
            ServiceRpcReply::Success(response)
        );
    }

    #[test]
    fn node_summary_limit_only_applies_to_nodes_list() {
        let summary_request = ServiceRpcRequest::controller_summary("summary").unwrap();
        let summary = ServiceRpcResponse::ControllerSummary {
            contract_version: SERVICE_RPC_CONTRACT_VERSION,
            request_id: "summary".to_owned(),
            result: ServiceRpcControllerSummary {
                node_count: (MAX_SERVICE_RPC_NODE_SUMMARIES + 1) as u32,
                online_node_count: 0,
                active_node_id: None,
                uptime_seconds: 1,
            },
        };
        assert!(summary.to_frame(&summary_request).is_ok());

        let list_request = ServiceRpcRequest::nodes_list("list").unwrap();
        let list = ServiceRpcResponse::NodesList {
            contract_version: SERVICE_RPC_CONTRACT_VERSION,
            request_id: "list".to_owned(),
            result: vec![sample_node(); MAX_SERVICE_RPC_NODE_SUMMARIES + 1],
            active_node_id: None,
        };
        assert_eq!(
            list.to_frame(&list_request),
            Err(ServiceRpcFrameError::InvalidResponse)
        );
    }

    #[test]
    fn oversized_request_and_response_frames_are_rejected() {
        let request = vec![b' '; MAX_SERVICE_RPC_REQUEST_BYTES + 1];
        assert_eq!(
            ServiceRpcRequest::from_frame(&request),
            Err(ServiceRpcFrameError::RequestTooLarge)
        );

        let request = ServiceRpcRequest::nodes_list("r1").unwrap();
        let response = vec![b' '; MAX_SERVICE_RPC_RESPONSE_BYTES + 1];
        assert_eq!(
            ServiceRpcResponse::from_frame(&response, &request),
            Err(ServiceRpcFrameError::ResponseTooLarge)
        );

        let response = ServiceRpcResponse::NodeGetStatus {
            contract_version: SERVICE_RPC_CONTRACT_VERSION,
            request_id: "status".to_owned(),
            result: ServiceRpcNodeSummary {
                hardware: "x".repeat(MAX_SERVICE_RPC_RESPONSE_BYTES),
                ..sample_node()
            },
        };
        let request = ServiceRpcRequest::node_get_status("status", "node-1").unwrap();
        assert_eq!(
            response.to_frame(&request),
            Err(ServiceRpcFrameError::ResponseTooLarge)
        );
    }
}
