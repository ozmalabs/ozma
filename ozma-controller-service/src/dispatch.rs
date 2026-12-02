//! Local dispatcher for the fixed, read-only controller service RPC.
//!
//! Callers must complete transport admission and controller-user authorization
//! before dispatch. This module has no network listener or Connect integration.

use async_trait::async_trait;

use crate::service_rpc::{
    ServiceRpcAuthResult, ServiceRpcControllerSummary, ServiceRpcErrorCode,
    ServiceRpcErrorResponse, ServiceRpcNodeSummary, ServiceRpcOperation, ServiceRpcReply,
    ServiceRpcRequest, ServiceRpcResponse, MAX_SERVICE_RPC_NODE_SUMMARIES,
    SERVICE_RPC_CONTRACT_VERSION,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceRpcBackendError {
    Unauthenticated,
    Forbidden,
    NotFound,
    Unavailable,
    RateLimited,
    Internal,
}

impl ServiceRpcBackendError {
    fn error_code(self) -> ServiceRpcErrorCode {
        match self {
            Self::Unauthenticated => ServiceRpcErrorCode::Unauthenticated,
            Self::Forbidden => ServiceRpcErrorCode::Forbidden,
            Self::NotFound => ServiceRpcErrorCode::NotFound,
            Self::Unavailable => ServiceRpcErrorCode::Unavailable,
            Self::RateLimited => ServiceRpcErrorCode::RateLimited,
            Self::Internal => ServiceRpcErrorCode::Internal,
        }
    }
}

/// Backend operations needed by the bounded read-only RPC surface.
///
/// Implementations must apply the authenticated controller user's existing
/// permissions. The dispatcher does not infer authorization from a Connect
/// grant or from the request's node ID.
#[async_trait]
pub trait ServiceRpcBackend: Send + Sync {
    /// Authenticate one real local controller user. Credentials must not be
    /// retained by the dispatcher or reflected in the RPC response.
    async fn auth_login(
        &self,
        username: &str,
        password: &str,
    ) -> Result<(), ServiceRpcBackendError>;

    async fn controller_summary(
        &self,
    ) -> Result<ServiceRpcControllerSummary, ServiceRpcBackendError>;

    async fn nodes_list(
        &self,
        limit: usize,
    ) -> Result<(Vec<ServiceRpcNodeSummary>, Option<String>), ServiceRpcBackendError>;

    async fn node_get_status(
        &self,
        node_id: &str,
    ) -> Result<ServiceRpcNodeSummary, ServiceRpcBackendError>;
}

/// Dispatch one already-validated request and return a bounded typed reply.
pub async fn dispatch_service_rpc<B>(request: &ServiceRpcRequest, backend: &B) -> ServiceRpcReply
where
    B: ServiceRpcBackend + ?Sized,
{
    let response =
        match request.operation() {
            ServiceRpcOperation::ControllerSummary => {
                backend.controller_summary().await.map(|result| {
                    ServiceRpcResponse::ControllerSummary {
                        contract_version: SERVICE_RPC_CONTRACT_VERSION,
                        request_id: request.request_id().to_owned(),
                        result,
                    }
                })
            }
            ServiceRpcOperation::NodesList => backend
                .nodes_list(MAX_SERVICE_RPC_NODE_SUMMARIES)
                .await
                .and_then(|(result, active_node_id)| {
                    if result.len() > MAX_SERVICE_RPC_NODE_SUMMARIES {
                        return Err(ServiceRpcBackendError::Internal);
                    }
                    Ok(ServiceRpcResponse::NodesList {
                        contract_version: SERVICE_RPC_CONTRACT_VERSION,
                        request_id: request.request_id().to_owned(),
                        result,
                        active_node_id,
                    })
                }),
            ServiceRpcOperation::NodeGetStatus => {
                let Some(node_id) = request.node_id() else {
                    return failure(request, ServiceRpcErrorCode::InvalidRequest);
                };
                backend.node_get_status(node_id).await.map(|result| {
                    ServiceRpcResponse::NodeGetStatus {
                        contract_version: SERVICE_RPC_CONTRACT_VERSION,
                        request_id: request.request_id().to_owned(),
                        result,
                    }
                })
            }
            ServiceRpcOperation::AuthLogin => {
                let (Some(username), Some(password)) = (request.username(), request.password())
                else {
                    return failure(request, ServiceRpcErrorCode::InvalidRequest);
                };
                backend.auth_login(username, password).await.map(|()| {
                    ServiceRpcResponse::AuthLogin {
                        contract_version: SERVICE_RPC_CONTRACT_VERSION,
                        request_id: request.request_id().to_owned(),
                        result: ServiceRpcAuthResult {
                            authenticated: true,
                        },
                    }
                })
            }
        };

    match response {
        Ok(response) if response.to_frame(request).is_ok() => ServiceRpcReply::Success(response),
        Ok(_) => failure(request, ServiceRpcErrorCode::Internal),
        Err(error) => failure(request, error.error_code()),
    }
}

fn failure(request: &ServiceRpcRequest, code: ServiceRpcErrorCode) -> ServiceRpcReply {
    ServiceRpcReply::Error(ServiceRpcErrorResponse::new(request, code))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct TestBackend {
        list_limit: Mutex<Option<usize>>,
        summary_error: Option<ServiceRpcBackendError>,
        list_error: Option<ServiceRpcBackendError>,
        node_error: Option<ServiceRpcBackendError>,
        ignore_list_limit: bool,
        nodes: Vec<ServiceRpcNodeSummary>,
    }

    #[async_trait]
    impl ServiceRpcBackend for TestBackend {
        async fn auth_login(
            &self,
            _username: &str,
            _password: &str,
        ) -> Result<(), ServiceRpcBackendError> {
            Ok(())
        }

        async fn controller_summary(
            &self,
        ) -> Result<ServiceRpcControllerSummary, ServiceRpcBackendError> {
            if let Some(error) = self.summary_error {
                return Err(error);
            }
            Ok(ServiceRpcControllerSummary {
                node_count: self.nodes.len() as u32,
                online_node_count: self.nodes.iter().filter(|node| node.online).count() as u32,
                active_node_id: self
                    .nodes
                    .iter()
                    .find(|node| node.active)
                    .map(|node| node.node_id.clone()),
                uptime_seconds: 60,
            })
        }

        async fn nodes_list(
            &self,
            limit: usize,
        ) -> Result<(Vec<ServiceRpcNodeSummary>, Option<String>), ServiceRpcBackendError> {
            *self.list_limit.lock().expect("list limit mutex") = Some(limit);
            if let Some(error) = self.list_error {
                return Err(error);
            }
            let nodes = if self.ignore_list_limit {
                self.nodes.clone()
            } else {
                self.nodes.iter().take(limit).cloned().collect()
            };
            let active = self
                .nodes
                .iter()
                .find(|node| node.active)
                .map(|node| node.node_id.clone());
            Ok((nodes, active))
        }

        async fn node_get_status(
            &self,
            node_id: &str,
        ) -> Result<ServiceRpcNodeSummary, ServiceRpcBackendError> {
            if let Some(error) = self.node_error {
                return Err(error);
            }
            self.nodes
                .iter()
                .find(|node| node.node_id == node_id)
                .cloned()
                .ok_or(ServiceRpcBackendError::NotFound)
        }
    }

    fn sample_node(node_id: &str, active: bool, online: bool) -> ServiceRpcNodeSummary {
        ServiceRpcNodeSummary {
            node_id: node_id.to_owned(),
            role: "controller".to_owned(),
            hardware: "test-hardware".to_owned(),
            firmware_version: "test-1".to_owned(),
            machine_class: "test-class".to_owned(),
            capabilities: vec!["status".to_owned()],
            online,
            active,
            display_count: 0,
        }
    }

    fn success(reply: ServiceRpcReply) -> ServiceRpcResponse {
        match reply {
            ServiceRpcReply::Success(response) => response,
            ServiceRpcReply::Error(error) => panic!("unexpected RPC error: {:?}", error.code()),
        }
    }

    fn error(reply: ServiceRpcReply) -> ServiceRpcErrorCode {
        match reply {
            ServiceRpcReply::Success(_) => panic!("unexpected RPC success"),
            ServiceRpcReply::Error(error) => error.code(),
        }
    }

    #[tokio::test]
    async fn dispatches_controller_summary() {
        let backend = TestBackend {
            nodes: vec![
                sample_node("node-a", true, true),
                sample_node("node-b", false, false),
            ],
            ..Default::default()
        };
        let request = ServiceRpcRequest::controller_summary("summary-1").unwrap();

        let reply = dispatch_service_rpc(&request, &backend).await;

        assert_eq!(
            success(reply),
            ServiceRpcResponse::ControllerSummary {
                contract_version: SERVICE_RPC_CONTRACT_VERSION,
                request_id: "summary-1".to_owned(),
                result: ServiceRpcControllerSummary {
                    node_count: 2,
                    online_node_count: 1,
                    active_node_id: Some("node-a".to_owned()),
                    uptime_seconds: 60,
                },
            }
        );
    }

    #[tokio::test]
    async fn dispatches_node_list_with_protocol_limit() {
        let backend = TestBackend {
            nodes: vec![sample_node("node-a", true, true)],
            ..Default::default()
        };
        let request = ServiceRpcRequest::nodes_list("list-1").unwrap();

        let reply = dispatch_service_rpc(&request, &backend).await;

        assert_eq!(
            success(reply),
            ServiceRpcResponse::NodesList {
                contract_version: SERVICE_RPC_CONTRACT_VERSION,
                request_id: "list-1".to_owned(),
                result: vec![sample_node("node-a", true, true)],
                active_node_id: Some("node-a".to_owned()),
            }
        );
        assert_eq!(
            *backend.list_limit.lock().expect("list limit mutex"),
            Some(MAX_SERVICE_RPC_NODE_SUMMARIES)
        );
    }

    #[tokio::test]
    async fn dispatches_node_status_and_maps_unknown_node() {
        let backend = TestBackend {
            nodes: vec![sample_node("node-a", false, true)],
            ..Default::default()
        };
        let known = ServiceRpcRequest::node_get_status("node-1", "node-a").unwrap();
        assert_eq!(
            success(dispatch_service_rpc(&known, &backend).await),
            ServiceRpcResponse::NodeGetStatus {
                contract_version: SERVICE_RPC_CONTRACT_VERSION,
                request_id: "node-1".to_owned(),
                result: sample_node("node-a", false, true),
            }
        );

        let unknown = ServiceRpcRequest::node_get_status("node-2", "missing").unwrap();
        assert_eq!(
            error(dispatch_service_rpc(&unknown, &backend).await),
            ServiceRpcErrorCode::NotFound
        );
    }

    #[tokio::test]
    async fn maps_unauthorized_backend_results_to_sanitized_errors() {
        let backend = TestBackend {
            summary_error: Some(ServiceRpcBackendError::Forbidden),
            ..Default::default()
        };
        let request = ServiceRpcRequest::controller_summary("denied-1").unwrap();

        assert_eq!(
            error(dispatch_service_rpc(&request, &backend).await),
            ServiceRpcErrorCode::Forbidden
        );
    }

    #[tokio::test]
    async fn maps_unknown_backend_failure_to_sanitized_internal_error() {
        let backend = TestBackend {
            summary_error: Some(ServiceRpcBackendError::Internal),
            ..Default::default()
        };
        let request = ServiceRpcRequest::controller_summary("internal-1").unwrap();

        assert_eq!(
            error(dispatch_service_rpc(&request, &backend).await),
            ServiceRpcErrorCode::Internal
        );
    }

    #[tokio::test]
    async fn rejects_backend_node_list_that_exceeds_limit() {
        let backend = TestBackend {
            ignore_list_limit: true,
            nodes: (0..=MAX_SERVICE_RPC_NODE_SUMMARIES)
                .map(|index| sample_node(&format!("node-{index}"), false, true))
                .collect(),
            ..Default::default()
        };
        let request = ServiceRpcRequest::nodes_list("too-many-1").unwrap();

        assert_eq!(
            error(dispatch_service_rpc(&request, &backend).await),
            ServiceRpcErrorCode::Internal
        );
    }

    #[tokio::test]
    async fn rejects_backend_response_that_exceeds_frame_limit() {
        let backend = TestBackend {
            nodes: vec![ServiceRpcNodeSummary {
                hardware: "x".repeat(100_000),
                ..sample_node("node-a", false, true)
            }],
            ..Default::default()
        };
        let request = ServiceRpcRequest::node_get_status("oversized-1", "node-a").unwrap();

        assert_eq!(
            error(dispatch_service_rpc(&request, &backend).await),
            ServiceRpcErrorCode::Internal
        );
    }
}
