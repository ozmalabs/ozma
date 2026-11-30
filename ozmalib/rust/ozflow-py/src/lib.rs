use async_trait::async_trait;
use ozflow::{
    cap_workflow_peer as rust_cap_workflow_peer, common_node_registry,
    validate_workflow as rust_validate_workflow, AllowAllSsrfGuard, CodeRunner, DefaultSsrfGuard,
    EventBus, ExecutionRecord, Host, InMemoryEventBus, InMemoryStore, Items, NodeContext,
    NodeResult, NodeType, OzflowError, ParamField, ParamSchema, ParamType, Result as OzResult,
    SsrfGuard, Store, Workflow, WorkflowExecutor, API_ROUTES, CAP_WORKFLOW,
};
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

fn json_to_py(py: Python<'_>, val: &Value) -> PyResult<Py<PyAny>> {
    let serialized = serde_json::to_string(val)
        .map_err(|e| PyValueError::new_err(format!("json serialize error: {e}")))?;
    let json_mod = py.import_bound("json")?;
    let obj = json_mod.call_method1("loads", (serialized,))?;
    Ok(obj.unbind())
}

fn py_to_json(py: Python<'_>, obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    let json_mod = py.import_bound("json")?;
    let dumped: String = json_mod.call_method1("dumps", (obj,))?.extract()?;
    serde_json::from_str(&dumped)
        .map_err(|e| PyValueError::new_err(format!("json parse error: {e}")))
}

fn ozerr_to_py(err: OzflowError) -> PyErr {
    PyValueError::new_err(format!("[{}] {}", err.code(), err))
}

fn parse_param_type(s: &str) -> ParamType {
    match s.to_ascii_lowercase().as_str() {
        "string" | "str" => ParamType::String,
        "number" | "float" => ParamType::Number,
        "integer" | "int" => ParamType::Integer,
        "boolean" | "bool" => ParamType::Boolean,
        "object" | "dict" => ParamType::Object,
        "array" | "list" => ParamType::Array,
        _ => ParamType::Any,
    }
}

fn parse_py_schema(obj: &Bound<'_, PyAny>) -> ParamSchema {
    if obj.is_none() {
        return ParamSchema::default();
    }
    let mut fields = Vec::new();
    // Support dict {field_name: {"type": "string", "required": True}} or {"field_name": "string"}
    if let Ok(dict) = obj.downcast::<PyDict>() {
        for (k, v) in dict.iter() {
            if let Ok(name) = k.extract::<String>() {
                if let Ok(tstr) = v.extract::<String>() {
                    fields.push(ParamField::required(name, parse_param_type(&tstr)));
                } else if let Ok(sub) = v.downcast::<PyDict>() {
                    let tstr = sub
                        .get_item("type")
                        .ok()
                        .flatten()
                        .and_then(|x| x.extract::<String>().ok())
                        .unwrap_or_else(|| "any".to_string());
                    let required = sub
                        .get_item("required")
                        .ok()
                        .flatten()
                        .and_then(|x| x.extract::<bool>().ok())
                        .unwrap_or(false);
                    fields.push(ParamField {
                        name,
                        param_type: parse_param_type(&tstr),
                        required,
                    });
                }
            }
        }
        return ParamSchema::new(fields);
    }
    // Support list of dicts [{"name": ..., "type": ..., "required": ...}]
    if let Ok(list) = obj.downcast::<PyList>() {
        for item in list.iter() {
            if let Ok(sub) = item.downcast::<PyDict>() {
                if let Some(name) = sub
                    .get_item("name")
                    .ok()
                    .flatten()
                    .and_then(|x| x.extract::<String>().ok())
                {
                    let tstr = sub
                        .get_item("type")
                        .ok()
                        .flatten()
                        .and_then(|x| x.extract::<String>().ok())
                        .unwrap_or_else(|| "any".to_string());
                    let required = sub
                        .get_item("required")
                        .ok()
                        .flatten()
                        .and_then(|x| x.extract::<bool>().ok())
                        .unwrap_or(false);
                    fields.push(ParamField {
                        name,
                        param_type: parse_param_type(&tstr),
                        required,
                    });
                }
            }
        }
    }
    ParamSchema::new(fields)
}

struct PyNodeTypeBridge {
    name: String,
    is_trigger_flag: bool,
    schema: ParamSchema,
    py_obj: Py<PyAny>,
}

impl PyNodeTypeBridge {
    fn from_py(py: Python<'_>, fallback_name: String, obj: Py<PyAny>) -> PyResult<Self> {
        let bound = obj.bind(py);
        let name = bound
            .getattr("name")
            .ok()
            .and_then(|a| a.extract::<String>().ok())
            .unwrap_or(fallback_name);

        let is_trigger_flag = bound
            .getattr("is_trigger")
            .ok()
            .and_then(|a| {
                if a.is_callable() {
                    a.call0().ok().and_then(|r| r.extract::<bool>().ok())
                } else {
                    a.extract::<bool>().ok()
                }
            })
            .unwrap_or(false);

        let schema = bound
            .getattr("params_schema")
            .ok()
            .map(|a| {
                if a.is_callable() {
                    a.call0()
                        .map(|r| parse_py_schema(&r))
                        .unwrap_or_default()
                } else {
                    parse_py_schema(&a)
                }
            })
            .unwrap_or_default();

        Ok(Self {
            name,
            is_trigger_flag,
            schema,
            py_obj: obj,
        })
    }
}

#[async_trait]
impl NodeType for PyNodeTypeBridge {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_trigger(&self) -> bool {
        self.is_trigger_flag
    }

    fn params_schema(&self) -> ParamSchema {
        self.schema.clone()
    }

    async fn run(&self, items: Items, ctx: &NodeContext) -> OzResult<NodeResult> {
        let py_obj = Python::with_gil(|py| self.py_obj.clone_ref(py));
        let node_id = ctx.node_id.clone();
        let workflow_id = ctx.workflow_id.clone();
        let workflow_name = ctx.workflow_name.clone();
        let workflow_enabled = ctx.workflow_enabled;
        let params = ctx.params.clone();
        let event = ctx.event.clone();

        tokio::task::spawn_blocking(move || {
            Python::with_gil(|py| -> OzResult<NodeResult> {
                let py_items = json_to_py(py, &Value::Array(items))
                    .map_err(|e| OzflowError::NodeExecution {
                        node_id: node_id.clone(),
                        message: e.to_string(),
                    })?;

                let ctx_dict = PyDict::new_bound(py);
                let _ = ctx_dict.set_item("workflow_id", &workflow_id);
                let _ = ctx_dict.set_item("workflow_name", &workflow_name);
                let _ = ctx_dict.set_item("workflow_enabled", workflow_enabled);
                let _ = ctx_dict.set_item("node_id", &node_id);
                if let Ok(p) = json_to_py(py, &params) {
                    let _ = ctx_dict.set_item("params", p);
                }
                if let Ok(ev) = json_to_py(py, &event) {
                    let _ = ctx_dict.set_item("event", ev);
                }

                let res = py_obj
                    .bind(py)
                    .call_method1("run", (py_items, ctx_dict))
                    .map_err(|e| OzflowError::NodeExecution {
                        node_id: node_id.clone(),
                        message: e.to_string(),
                    })?;

                // Accept list[dict], dict{"items": ..., "outputs": ...}, or object with .items/.outputs
                if res.is_instance_of::<PyList>() {
                    let val = py_to_json(py, &res).map_err(|e| OzflowError::NodeExecution {
                        node_id: node_id.clone(),
                        message: e.to_string(),
                    })?;
                    let out_items = val.as_array().cloned().unwrap_or_default();
                    return Ok(NodeResult::new(out_items));
                }

                if let Ok(dict) = res.downcast::<PyDict>() {
                    let val = py_to_json(py, dict.as_any()).map_err(|e| OzflowError::NodeExecution {
                        node_id: node_id.clone(),
                        message: e.to_string(),
                    })?;
                    let out_items = val
                        .get("items")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let mut outputs: HashMap<String, Items> = HashMap::new();
                    if let Some(obj) = val.get("outputs").and_then(|v| v.as_object()) {
                        for (k, v) in obj {
                            if let Some(arr) = v.as_array() {
                                outputs.insert(k.clone(), arr.clone());
                            }
                        }
                    }
                    if out_items.is_empty() && !outputs.is_empty() {
                        return Ok(NodeResult::with_outputs(outputs));
                    }
                    return Ok(NodeResult {
                        items: out_items,
                        outputs,
                    });
                }

                // Object with .items and optional .outputs attributes
                let items_attr = res.getattr("items").map_err(|e| OzflowError::NodeExecution {
                    node_id: node_id.clone(),
                    message: format!("invalid NodeType.run return value: {e}"),
                })?;
                let items_val =
                    py_to_json(py, &items_attr).map_err(|e| OzflowError::NodeExecution {
                        node_id: node_id.clone(),
                        message: e.to_string(),
                    })?;
                let out_items = items_val.as_array().cloned().unwrap_or_default();

                let mut outputs: HashMap<String, Items> = HashMap::new();
                if let Ok(outputs_attr) = res.getattr("outputs") {
                    if !outputs_attr.is_none() {
                        if let Ok(out_val) = py_to_json(py, &outputs_attr) {
                            if let Some(obj) = out_val.as_object() {
                                for (k, v) in obj {
                                    if let Some(arr) = v.as_array() {
                                        outputs.insert(k.clone(), arr.clone());
                                    }
                                }
                            }
                        }
                    }
                }
                if out_items.is_empty() && !outputs.is_empty() {
                    Ok(NodeResult::with_outputs(outputs))
                } else {
                    Ok(NodeResult {
                        items: out_items,
                        outputs,
                    })
                }
            })
        })
        .await
        .map_err(|e| OzflowError::NodeExecution {
            node_id: ctx.node_id.clone(),
            message: format!("python node task panicked: {e}"),
        })?
    }
}

struct PyEventBusBridge {
    py_events: Py<PyAny>,
}

#[async_trait]
impl EventBus for PyEventBusBridge {
    async fn emit(&self, event_type: &str, payload: Value) {
        let py_events = Python::with_gil(|py| self.py_events.clone_ref(py));
        let event_type = event_type.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            Python::with_gil(|py| {
                if let Ok(py_payload) = json_to_py(py, &payload) {
                    let _ = py_events.bind(py).call_method1("emit", (event_type, py_payload));
                }
            });
        })
        .await;
    }
}

struct PyCodeRunnerBridge {
    py_runner: Py<PyAny>,
}

#[async_trait]
impl CodeRunner for PyCodeRunnerBridge {
    async fn run_code(&self, code: &str, items: Items, timeout_ms: u64) -> OzResult<Items> {
        let py_runner = Python::with_gil(|py| self.py_runner.clone_ref(py));
        let code = code.to_string();
        tokio::task::spawn_blocking(move || {
            Python::with_gil(|py| -> OzResult<Items> {
                let py_items = json_to_py(py, &Value::Array(items))
                    .map_err(|e| OzflowError::Host(e.to_string()))?;
                let bound = py_runner.bind(py);
                let res = if bound.hasattr("run_code").unwrap_or(false) {
                    bound.call_method1("run_code", (code, py_items, timeout_ms))
                } else {
                    bound.call1((code, py_items, timeout_ms))
                }
                .map_err(|e| OzflowError::NodeExecution {
                    node_id: "code".to_string(),
                    message: e.to_string(),
                })?;
                let val = py_to_json(py, &res).map_err(|e| OzflowError::NodeExecution {
                    node_id: "code".to_string(),
                    message: e.to_string(),
                })?;
                Ok(val.as_array().cloned().unwrap_or_default())
            })
        })
        .await
        .map_err(|e| OzflowError::Host(format!("code runner task failed: {e}")))?
    }
}

struct PyHostBridge {
    name: String,
    py_host: Option<Py<PyAny>>,
    store: Arc<InMemoryStore>,
    events: Arc<dyn EventBus>,
    registry: HashMap<String, Arc<dyn NodeType>>,
    code_runner: Option<Arc<dyn CodeRunner>>,
    ssrf_guard: Arc<dyn SsrfGuard>,
}

impl PyHostBridge {
    fn new(py: Python<'_>, host: Option<Py<PyAny>>) -> PyResult<Self> {
        let mut registry = common_node_registry();
        let store = Arc::new(InMemoryStore::new());
        let mut events: Arc<dyn EventBus> = Arc::new(InMemoryEventBus::new());
        let mut name = "python-host".to_string();
        let mut code_runner: Option<Arc<dyn CodeRunner>> = None;
        let mut ssrf_guard: Arc<dyn SsrfGuard> = Arc::new(DefaultSsrfGuard);

        if let Some(ref h) = host {
            let bound = h.bind(py);
            if let Ok(n) = bound.getattr("name").and_then(|a| a.extract::<String>()) {
                name = n;
            }

            if let Ok(nt_attr) = bound.getattr("node_types") {
                let nt_obj = if nt_attr.is_callable() {
                    nt_attr.call0()?
                } else {
                    nt_attr
                };
                if !nt_obj.is_none() {
                    if let Ok(dict) = nt_obj.downcast::<PyDict>() {
                        for (k, v) in dict.iter() {
                            let key: String = k.extract()?;
                            let bridge =
                                PyNodeTypeBridge::from_py(py, key.clone(), v.unbind())?;
                            registry.insert(key, Arc::new(bridge));
                        }
                    }
                }
            }

            if let Ok(ev_attr) = bound.getattr("events") {
                let ev_obj = if ev_attr.is_callable() {
                    ev_attr.call0()?
                } else {
                    ev_attr
                };
                if !ev_obj.is_none() {
                    events = Arc::new(PyEventBusBridge {
                        py_events: ev_obj.unbind(),
                    });
                }
            }

            if let Ok(cr_attr) = bound.getattr("code_runner") {
                let cr_obj = if cr_attr.is_callable() {
                    cr_attr.call0()?
                } else {
                    cr_attr
                };
                if !cr_obj.is_none() {
                    code_runner = Some(Arc::new(PyCodeRunnerBridge {
                        py_runner: cr_obj.unbind(),
                    }));
                }
            }

            if let Ok(allow) = bound
                .getattr("allow_all_ssrf")
                .and_then(|a| a.extract::<bool>())
            {
                if allow {
                    ssrf_guard = Arc::new(AllowAllSsrfGuard);
                }
            }
        }

        // Default to ozmalib.workflow._run_sandboxed_code if host did not supply one.
        if code_runner.is_none() {
            if let Ok(wf_mod) = py.import_bound("ozmalib.workflow") {
                if let Ok(runner_fn) = wf_mod.getattr("_run_sandboxed_code") {
                    code_runner = Some(Arc::new(PyCodeRunnerBridge {
                        py_runner: runner_fn.unbind(),
                    }));
                }
            }
        }

        Ok(Self {
            name,
            py_host: host,
            store,
            events,
            registry,
            code_runner,
            ssrf_guard,
        })
    }
}

impl Host for PyHostBridge {
    fn name(&self) -> &str {
        &self.name
    }

    fn node_types(&self) -> HashMap<String, Arc<dyn NodeType>> {
        self.registry.clone()
    }

    fn store(&self) -> Arc<dyn Store> {
        self.store.clone()
    }

    fn events(&self) -> Arc<dyn EventBus> {
        self.events.clone()
    }

    fn secret(&self, name: &str) -> Option<String> {
        let host = self.py_host.as_ref()?;
        Python::with_gil(|py| {
            let bound = host.bind(py);
            let res = bound.call_method1("secret", (name,)).ok()?;
            if res.is_none() {
                None
            } else {
                res.extract::<String>().ok()
            }
        })
    }

    fn ssrf_guard(&self) -> Arc<dyn SsrfGuard> {
        self.ssrf_guard.clone()
    }

    fn code_runner(&self) -> Option<Arc<dyn CodeRunner>> {
        self.code_runner.clone()
    }
}

/// Validate workflow JSON (DAG acyclicity, trigger count == 1, node types & param schemas).
/// Returns JSON string `{"trigger_node_id": ..., "topo_order": [...]}` or raises `ValueError`.
#[pyfunction]
#[pyo3(signature = (workflow_json, host=None))]
fn validate_workflow(
    py: Python<'_>,
    workflow_json: &str,
    host: Option<Py<PyAny>>,
) -> PyResult<String> {
    let workflow: Workflow = serde_json::from_str(workflow_json)
        .map_err(|e| PyValueError::new_err(format!("invalid workflow JSON: {e}")))?;
    let bridge = PyHostBridge::new(py, host)?;
    let registry = bridge.node_types();
    let validated = rust_validate_workflow(&workflow, &registry).map_err(ozerr_to_py)?;
    serde_json::to_string(&json!({
        "trigger_node_id": validated.trigger_node_id,
        "topo_order": validated.topo_order,
    }))
    .map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

/// Execute a workflow JSON with the given trigger_type, event_json, optional Host, and optional initial_items_json.
/// Returns serialized `ExecutionRecord` JSON string.
#[pyfunction]
#[pyo3(signature = (workflow_json, trigger_type="manual", event_json="{}", host=None, initial_items_json=None))]
fn execute_workflow(
    py: Python<'_>,
    workflow_json: &str,
    trigger_type: &str,
    event_json: &str,
    host: Option<Py<PyAny>>,
    initial_items_json: Option<&str>,
) -> PyResult<String> {
    let _ = trigger_type;
    let workflow: Workflow = serde_json::from_str(workflow_json)
        .map_err(|e| PyValueError::new_err(format!("invalid workflow JSON: {e}")))?;
    let event: Value = serde_json::from_str(event_json)
        .map_err(|e| PyValueError::new_err(format!("invalid event JSON: {e}")))?;
    let initial_items: Items = match initial_items_json {
        Some(raw) => serde_json::from_str(raw)
            .map_err(|e| PyValueError::new_err(format!("invalid initial_items JSON: {e}")))?,
        None => Vec::new(),
    };

    let bridge = Arc::new(PyHostBridge::new(py, host)?);
    let executor = WorkflowExecutor::new(bridge);

    let record: ExecutionRecord = py
        .allow_threads(|| {
            let rt = tokio::runtime::Runtime::new()
                .map_err(|e| PyRuntimeError::new_err(format!("tokio runtime error: {e}")))?;
            rt.block_on(executor.execute(&workflow, event, initial_items))
                .map_err(ozerr_to_py)
        })?;

    serde_json::to_string(&record).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

/// Return canonical REST API route templates as `(method, path)` tuples.
#[pyfunction]
fn api_routes() -> Vec<(String, String)> {
    API_ROUTES
        .iter()
        .map(|r| (r.method.to_string(), r.path.to_string()))
        .collect()
}

/// Return canonical REST API route templates as `(method, path, name, scope)` tuples.
#[pyfunction]
fn api_route_details() -> Vec<(String, String, String, String)> {
    API_ROUTES
        .iter()
        .map(|r| {
            (
                r.method.to_string(),
                r.path.to_string(),
                r.name.to_string(),
                r.scope.to_string(),
            )
        })
        .collect()
}

/// Return the workflow capability identifier (`automation.workflow`).
#[pyfunction]
fn cap_workflow() -> &'static str {
    CAP_WORKFLOW
}

/// Return the peer workflow capability identifier (`automation.workflow.peer:<name>`).
#[pyfunction]
fn cap_workflow_peer(peer_name: &str) -> String {
    rust_cap_workflow_peer(peer_name)
}

#[pymodule]
fn _ozflow(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(validate_workflow, m)?)?;
    m.add_function(wrap_pyfunction!(execute_workflow, m)?)?;
    m.add_function(wrap_pyfunction!(api_routes, m)?)?;
    m.add_function(wrap_pyfunction!(api_route_details, m)?)?;
    m.add_function(wrap_pyfunction!(cap_workflow, m)?)?;
    m.add_function(wrap_pyfunction!(cap_workflow_peer, m)?)?;
    Ok(())
}
