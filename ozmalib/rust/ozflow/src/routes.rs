/// Capability advertised by any host embedding `ozflow` (R7).
pub const CAP_WORKFLOW: &str = "automation.workflow";

/// Capability advertised when a peer integration node is live (R7).
pub fn cap_workflow_peer(peer_name: &str) -> String {
    format!("automation.workflow.peer:{peer_name}")
}

/// Shared REST API route template (R4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteTemplate {
    pub method: &'static str,
    pub path: &'static str,
    pub name: &'static str,
    pub scope: &'static str,
}

/// Canonical route templates mounted by every host under its API prefix (R4).
pub const API_ROUTES: &[RouteTemplate] = &[
    RouteTemplate {
        method: "GET",
        path: "/workflows",
        name: "list_workflows",
        scope: "workflows:read",
    },
    RouteTemplate {
        method: "POST",
        path: "/workflows",
        name: "create_workflow",
        scope: "workflows:write",
    },
    RouteTemplate {
        method: "GET",
        path: "/workflows/{id}",
        name: "get_workflow",
        scope: "workflows:read",
    },
    RouteTemplate {
        method: "PUT",
        path: "/workflows/{id}",
        name: "update_workflow",
        scope: "workflows:write",
    },
    RouteTemplate {
        method: "DELETE",
        path: "/workflows/{id}",
        name: "delete_workflow",
        scope: "workflows:write",
    },
    RouteTemplate {
        method: "POST",
        path: "/workflows/{id}/enable",
        name: "enable_workflow",
        scope: "workflows:write",
    },
    RouteTemplate {
        method: "POST",
        path: "/workflows/{id}/disable",
        name: "disable_workflow",
        scope: "workflows:write",
    },
    RouteTemplate {
        method: "POST",
        path: "/workflows/{id}/run",
        name: "run_workflow",
        scope: "workflows:execute",
    },
    RouteTemplate {
        method: "GET",
        path: "/workflows/{id}/executions",
        name: "list_workflow_executions",
        scope: "workflows:read",
    },
    RouteTemplate {
        method: "GET",
        path: "/executions/{id}",
        name: "get_execution",
        scope: "workflows:read",
    },
    RouteTemplate {
        method: "POST",
        path: "/executions/{id}/cancel",
        name: "cancel_execution",
        scope: "workflows:execute",
    },
    RouteTemplate {
        method: "GET",
        path: "/workflows/{id}/webhook-path",
        name: "get_webhook_path",
        scope: "workflows:read",
    },
];
