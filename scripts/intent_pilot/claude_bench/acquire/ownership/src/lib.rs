//! Offline ownership validation, conservative value classification, and
//! memory-budget representation/eviction planning for long-context host graphs.

pub mod classify;
pub mod error;
pub mod model;
pub mod plan;

pub use classify::{
    classify_input, classify_json, classify_value, ClassificationReport, NodeClassification,
    Summary, PRIMARY_CLASSES,
};
pub use error::OwnershipError;
pub use model::{
    canonical_digest, parse_graph_value, parse_json_value, parse_measurements_value,
    parse_plan_request_value, AliasEdge, GraphInput, Lifetime, Mutability, NodeInput, SessionInfo,
    CLASSIFICATION_SCHEMA, GRAPH_SCHEMA, MEASUREMENTS_SCHEMA, PLAN_REQUEST_SCHEMA, PLAN_SCHEMA,
};
pub use plan::{
    plan_from_json_bytes, plan_from_request_json_bytes, plan_from_values, NodePlan,
    PlanConstraints, PlanParams, PlanReport, PlanSavings, PlanSummary, PlanTotals,
};
