//! Bounded graph-derived Rust code generator for a pure integer JS expression.
//!
//! Input is the JSON emitted by `ozagia.index.js_graph.aperture_input`.
//! The generator validates an explicit grammar allowlist over the graph, then
//! emits checked Rust from the validated operations. Source text is never
//! pasted into the output, and nothing is executed by this crate.

use serde_json::{Map, Value};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::process;

const GRAPH_SCHEMA: &str = "ozagia.js-component/2";
const MAX_NODES: usize = 512;
const MAX_EDGES: usize = 1024;
const MAX_PARAMS: usize = 8;
const MAX_DEPTH: usize = 48;
const MAX_EXPR_NODES: usize = 256;
const MAX_LITERAL: i64 = 1_000_000;

#[derive(Debug)]
struct Reject {
    code: &'static str,
    detail: String,
}

impl Reject {
    fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Reject {
            code,
            detail: detail.into(),
        }
    }
}

struct Node {
    typ: String,
    attrs: Map<String, Value>,
}

impl Node {
    fn token(&self) -> Result<&str, Reject> {
        match self.attrs.get("token") {
            Some(Value::String(s)) => Ok(s.as_str()),
            _ => Err(Reject::new("invalid_graph", "leaf node lacks string token")),
        }
    }

    fn symbol(&self) -> Result<Option<usize>, Reject> {
        match self.attrs.get("symbol") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(n)) => {
                let v = n
                    .as_u64()
                    .ok_or_else(|| Reject::new("invalid_graph", "bad symbol id"))?;
                Ok(Some(v as usize))
            }
            _ => Err(Reject::new(
                "invalid_graph",
                "symbol attribute must be integer or null",
            )),
        }
    }

    fn is_private(&self) -> bool {
        matches!(self.attrs.get("private"), Some(Value::Bool(true)))
    }
}

struct Edge {
    src: usize,
    kind: String,
    tgt: usize,
    attrs: Map<String, Value>,
}

struct Graph {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    out: Vec<Vec<usize>>,
    used_nodes: Vec<bool>,
    used_edges: Vec<bool>,
}

#[derive(Clone, Copy)]
enum Op {
    Add,
    Sub,
    Mul,
}

enum Expr {
    Num(i64),
    Param(usize),
    Neg(Box<Expr>),
    Bin(Op, Box<Expr>, Box<Expr>),
}

impl Expr {
    fn stats(&self) -> Stats {
        let mut s = Stats::default();
        s.visit(self, 1);
        s
    }
}

#[derive(Default)]
struct Stats {
    literals: usize,
    param_uses: usize,
    add: usize,
    sub: usize,
    mul: usize,
    neg: usize,
    max_depth: usize,
}

impl Stats {
    fn visit(&mut self, expr: &Expr, depth: usize) {
        if depth > self.max_depth {
            self.max_depth = depth;
        }
        match expr {
            Expr::Num(_) => self.literals += 1,
            Expr::Param(_) => self.param_uses += 1,
            Expr::Neg(inner) => {
                self.neg += 1;
                self.visit(inner, depth + 1);
            }
            Expr::Bin(op, left, right) => {
                match op {
                    Op::Add => self.add += 1,
                    Op::Sub => self.sub += 1,
                    Op::Mul => self.mul += 1,
                }
                self.visit(left, depth + 1);
                self.visit(right, depth + 1);
            }
        }
    }
}

struct Validated {
    arity: usize,
    expr: Expr,
    expr_nodes: usize,
}

fn invalid(detail: impl Into<String>) -> Reject {
    Reject::new("invalid_graph", detail)
}

fn edge_ordinal(edge: &Edge) -> Result<usize, Reject> {
    match edge.attrs.get("ordinal").and_then(Value::as_u64) {
        Some(v) if v <= usize::MAX as u64 => Ok(v as usize),
        _ => Err(invalid("edge lacks integer ordinal")),
    }
}

impl Graph {
    fn from_value(value: &Value) -> Result<Self, Reject> {
        let root = value
            .as_object()
            .ok_or_else(|| invalid("graph root must be object"))?;
        if root.len() != 2 || !root.contains_key("nodes") || !root.contains_key("edges") {
            return Err(invalid("graph root must contain exactly nodes and edges"));
        }
        let raw_nodes = root
            .get("nodes")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("nodes must be array"))?;
        let raw_edges = root
            .get("edges")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("edges must be array"))?;
        if raw_nodes.is_empty() || raw_nodes.len() > MAX_NODES {
            return Err(invalid(format!(
                "node count {} outside 1..={}",
                raw_nodes.len(),
                MAX_NODES
            )));
        }
        if raw_edges.len() > MAX_EDGES {
            return Err(invalid("edge budget exceeded"));
        }

        let mut nodes = Vec::with_capacity(raw_nodes.len());
        for (index, raw) in raw_nodes.iter().enumerate() {
            let obj = raw
                .as_object()
                .ok_or_else(|| invalid("node must be object"))?;
            if obj.len() != 3
                || !obj.contains_key("id")
                || !obj.contains_key("type")
                || !obj.contains_key("attrs")
            {
                return Err(invalid("node keys must be id, type, attrs"));
            }
            let id = obj
                .get("id")
                .and_then(Value::as_u64)
                .ok_or_else(|| invalid("node id must be unsigned integer"))?;
            if id != index as u64 {
                return Err(invalid("node ids must be dense and ordered"));
            }
            let typ = obj
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("node type must be string"))?;
            if typ.is_empty() || typ.len() > 64 {
                return Err(invalid("node type length out of bounds"));
            }
            let attrs = obj
                .get("attrs")
                .and_then(Value::as_object)
                .ok_or_else(|| invalid("node attrs must be object"))?;
            nodes.push(Node {
                typ: typ.to_string(),
                attrs: attrs.clone(),
            });
        }

        let mut edges = Vec::with_capacity(raw_edges.len());
        for raw in raw_edges {
            let obj = raw
                .as_object()
                .ok_or_else(|| invalid("edge must be object"))?;
            if obj.len() != 4
                || !obj.contains_key("src")
                || !obj.contains_key("type")
                || !obj.contains_key("tgt")
                || !obj.contains_key("attrs")
            {
                return Err(invalid("edge keys must be src, type, tgt, attrs"));
            }
            let src = obj
                .get("src")
                .and_then(Value::as_u64)
                .ok_or_else(|| invalid("edge src must be integer"))? as usize;
            let tgt = obj
                .get("tgt")
                .and_then(Value::as_u64)
                .ok_or_else(|| invalid("edge tgt must be integer"))? as usize;
            if src >= nodes.len() || tgt >= nodes.len() {
                return Err(invalid("edge endpoint out of range"));
            }
            if src == tgt {
                return Err(invalid("self edges are not allowlisted"));
            }
            let kind = obj
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("edge type must be string"))?;
            if kind.is_empty() || kind.len() > 32 {
                return Err(invalid("edge type length out of bounds"));
            }
            let attrs = obj
                .get("attrs")
                .and_then(Value::as_object)
                .ok_or_else(|| invalid("edge attrs must be object"))?;
            if kind == "binds_to" {
                if !attrs.is_empty() {
                    return Err(invalid("binds_to edge attrs must be empty"));
                }
            } else {
                if attrs.len() != 1 || attrs.get("ordinal").and_then(Value::as_u64).is_none() {
                    return Err(invalid("syntax edge attrs must contain only ordinal"));
                }
            }
            edges.push(Edge {
                src,
                kind: kind.to_string(),
                tgt,
                attrs: attrs.clone(),
            });
        }

        let mut out = vec![Vec::new(); nodes.len()];
        for (index, edge) in edges.iter().enumerate() {
            out[edge.src].push(index);
        }
        let node_count = nodes.len();
        let edge_count = edges.len();
        Ok(Graph {
            nodes,
            edges,
            out,
            used_nodes: vec![false; node_count],
            used_edges: vec![false; edge_count],
        })
    }

    fn mark_node(&mut self, id: usize) -> Result<(), Reject> {
        if self.used_nodes[id] {
            return Err(Reject::new(
                "denied_graph_shape",
                format!("node {id} reused or cyclic"),
            ));
        }
        self.used_nodes[id] = true;
        Ok(())
    }

    fn take_out(&mut self, id: usize) -> Result<Vec<usize>, Reject> {
        let list = self.out[id].clone();
        for &ei in &list {
            if self.used_edges[ei] {
                return Err(Reject::new(
                    "denied_graph_shape",
                    format!("edge {ei} reused"),
                ));
            }
            self.used_edges[ei] = true;
        }
        Ok(list)
    }

    fn ordered_children(&mut self, id: usize, code: &'static str) -> Result<Vec<usize>, Reject> {
        let list = self.take_out(id)?;
        let mut children = Vec::with_capacity(list.len());
        for ei in list {
            let edge = &self.edges[ei];
            if edge.kind != "child" {
                return Err(Reject::new(code, "expected ordered child edge"));
            }
            children.push((edge_ordinal(edge)?, edge.tgt));
        }
        children.sort_by_key(|(ordinal, _)| *ordinal);
        for (expected, (ordinal, _)) in children.iter().enumerate() {
            if *ordinal != expected {
                return Err(Reject::new(code, "child ordinals must be dense 0..n"));
            }
        }
        Ok(children.into_iter().map(|(_, target)| target).collect())
    }

    fn field_edges(
        &mut self,
        id: usize,
        expected: &[(&str, usize)],
        code: &'static str,
    ) -> Result<Vec<usize>, Reject> {
        let list = self.take_out(id)?;
        if list.len() != expected.len() {
            return Err(Reject::new(code, "wrong field edge count"));
        }
        let mut found = vec![None; expected.len()];
        for ei in list {
            let kind = self.edges[ei].kind.clone();
            let ordinal = edge_ordinal(&self.edges[ei])?;
            let slot = expected
                .iter()
                .position(|(name, _)| *name == kind)
                .ok_or_else(|| Reject::new(code, format!("unexpected edge field `{kind}`")))?;
            if found[slot].is_some() || ordinal != expected[slot].1 {
                return Err(Reject::new(code, "duplicate field or bad ordinal"));
            }
            found[slot] = Some(ei);
        }
        Ok(found
            .into_iter()
            .map(|slot| slot.expect("count checked"))
            .collect())
    }

    fn expect_leaf(
        &mut self,
        id: usize,
        expected_type: &str,
        expected_token: &str,
        code: &'static str,
    ) -> Result<(), Reject> {
        self.mark_node(id)?;
        if self.nodes[id].typ != expected_type || self.nodes[id].token()? != expected_token {
            return Err(Reject::new(code, "unexpected token leaf"));
        }
        let out = self.take_out(id)?;
        if !out.is_empty() {
            return Err(Reject::new(code, "token leaf must not have children"));
        }
        Ok(())
    }

    fn take_operator(
        &mut self,
        id: usize,
        allowed: &[&str],
        code: &'static str,
    ) -> Result<String, Reject> {
        self.mark_node(id)?;
        let typ = self.nodes[id].typ.clone();
        let token = self.nodes[id].token()?.to_string();
        let out = self.take_out(id)?;
        if !out.is_empty() || typ != token {
            return Err(Reject::new(code, "malformed operator node"));
        }
        if !allowed.iter().any(|candidate| *candidate == token) {
            return Err(Reject::new(
                code,
                format!("operator `{token}` is not allowlisted"),
            ));
        }
        Ok(token)
    }

    fn parse_formal_parameters(&mut self, id: usize) -> Result<HashMap<usize, usize>, Reject> {
        if self.nodes[id].typ != "formal_parameters" {
            return Err(Reject::new(
                "denied_parameter_shape",
                "parameters node type mismatch",
            ));
        }
        self.mark_node(id)?;
        let children = self.ordered_children(id, "denied_parameter_shape")?;
        if children.len() < 3 || children.len() % 2 == 0 {
            return Err(Reject::new(
                "denied_parameter_shape",
                "formal parameter list has bad shape",
            ));
        }
        let count = (children.len() - 1) / 2;
        if count == 0 || count > MAX_PARAMS {
            return Err(Reject::new(
                "denied_parameter_shape",
                "parameter count outside allowlist",
            ));
        }
        self.expect_leaf(children[0], "(", "(", "denied_parameter_shape")?;
        self.expect_leaf(
            children[children.len() - 1],
            ")",
            ")",
            "denied_parameter_shape",
        )?;
        let mut params = HashMap::new();
        for index in 0..count {
            let param_id = children[1 + 2 * index];
            if index + 1 < count {
                self.expect_leaf(
                    children[2 + 2 * index],
                    ",",
                    ",",
                    "denied_parameter_shape",
                )?;
            }
            if self.nodes[param_id].typ != "required_parameter" {
                return Err(Reject::new(
                    "denied_parameter_shape",
                    "only required plain parameters are allowlisted",
                ));
            }
            self.mark_node(param_id)?;
            let pattern_edges =
                self.field_edges(param_id, &[("pattern", 0)], "denied_parameter_shape")?;
            let decl_id = self.edges[pattern_edges[0]].tgt;
            if self.nodes[decl_id].typ != "identifier" {
                return Err(Reject::new(
                    "denied_parameter_shape",
                    "parameter pattern is not an identifier",
                ));
            }
            self.mark_node(decl_id)?;
            if !self.nodes[decl_id].is_private()
                || self.nodes[decl_id].attrs.contains_key("token")
                || self.nodes[decl_id].symbol()? != Some(decl_id)
            {
                return Err(Reject::new(
                    "denied_parameter_shape",
                    "parameter declaration is not a private bound identifier",
                ));
            }
            let out = self.take_out(decl_id)?;
            if !out.is_empty() {
                return Err(Reject::new(
                    "denied_parameter_shape",
                    "parameter declaration must not have outgoing edges",
                ));
            }
            params.insert(decl_id, index);
        }
        Ok(params)
    }

    fn parse_statement_block(
        &mut self,
        id: usize,
        params: &HashMap<usize, usize>,
        expr_nodes: &mut usize,
    ) -> Result<Expr, Reject> {
        if self.nodes[id].typ != "statement_block" {
            return Err(Reject::new(
                "denied_statement_shape",
                "function body must be a statement block",
            ));
        }
        self.mark_node(id)?;
        let children = self.ordered_children(id, "denied_statement_shape")?;
        if children.len() != 3 {
            return Err(Reject::new(
                "denied_statement_shape",
                "body must contain exactly one return statement",
            ));
        }
        self.expect_leaf(children[0], "{", "{", "denied_statement_shape")?;
        self.expect_leaf(children[2], "}", "}", "denied_statement_shape")?;
        let ret_id = children[1];
        if self.nodes[ret_id].typ != "return_statement" {
            return Err(Reject::new(
                "denied_statement_type",
                "only a single return statement is allowlisted",
            ));
        }
        self.mark_node(ret_id)?;
        let ret_children = self.ordered_children(ret_id, "denied_statement_shape")?;
        if ret_children.len() != 2 {
            return Err(Reject::new(
                "denied_statement_shape",
                "return statement must contain one expression",
            ));
        }
        self.expect_leaf(ret_children[0], "return", "return", "denied_statement_shape")?;
        self.parse_expr(ret_children[1], params, expr_nodes, 1)
    }

    fn parse_expr(
        &mut self,
        id: usize,
        params: &HashMap<usize, usize>,
        expr_nodes: &mut usize,
        depth: usize,
    ) -> Result<Expr, Reject> {
        if depth > MAX_DEPTH {
            return Err(Reject::new("denied_budget", "expression depth budget exceeded"));
        }
        *expr_nodes += 1;
        if *expr_nodes > MAX_EXPR_NODES {
            return Err(Reject::new("denied_budget", "expression node budget exceeded"));
        }
        let typ = self.nodes[id].typ.clone();
        match typ.as_str() {
            "number" => {
                self.mark_node(id)?;
                let out = self.take_out(id)?;
                if !out.is_empty() || self.nodes[id].symbol()?.is_some() {
                    return Err(Reject::new(
                        "denied_expression_shape",
                        "number node has forbidden edges or symbol",
                    ));
                }
                let token = self.nodes[id].token()?.to_string();
                let value = parse_literal(&token)?;
                Ok(Expr::Num(value))
            }
            "identifier" => {
                self.mark_node(id)?;
                if self.nodes[id].attrs.contains_key("token") {
                    return Err(Reject::new(
                        "denied_identifier",
                        "bound identifier reference must not carry source token",
                    ));
                }
                let symbol = self.nodes[id].symbol()?;
                let out = self.take_out(id)?;
                if out.len() != 1 {
                    return Err(Reject::new(
                        "denied_identifier",
                        "identifier must have exactly one binds_to edge",
                    ));
                }
                let edge = &self.edges[out[0]];
                if edge.kind != "binds_to" || !edge.attrs.is_empty() {
                    return Err(Reject::new(
                        "denied_identifier",
                        "identifier edge must be binds_to",
                    ));
                }
                let target = edge.tgt;
                if symbol != Some(target) {
                    return Err(Reject::new(
                        "denied_identifier",
                        "identifier symbol disagrees with binds_to target",
                    ));
                }
                let index = params.get(&target).copied().ok_or_else(|| {
                    Reject::new("denied_identifier", "identifier is not bound to a parameter")
                })?;
                Ok(Expr::Param(index))
            }
            "parenthesized_expression" => {
                self.mark_node(id)?;
                let children = self.ordered_children(id, "denied_expression_shape")?;
                if children.len() != 3 {
                    return Err(Reject::new(
                        "denied_expression_shape",
                        "parenthesized expression needs three children",
                    ));
                }
                self.expect_leaf(children[0], "(", "(", "denied_expression_shape")?;
                self.expect_leaf(children[2], ")", ")", "denied_expression_shape")?;
                self.parse_expr(children[1], params, expr_nodes, depth + 1)
            }
            "binary_expression" => {
                self.mark_node(id)?;
                let fields = self.field_edges(
                    id,
                    &[("left", 0), ("operator", 1), ("right", 2)],
                    "denied_expression_shape",
                )?;
                let op_id = self.edges[fields[1]].tgt;
                let left_id = self.edges[fields[0]].tgt;
                let right_id = self.edges[fields[2]].tgt;
                let op_token = self.take_operator(op_id, &["+", "-", "*"], "denied_operator")?;
                let op = match op_token.as_str() {
                    "+" => Op::Add,
                    "-" => Op::Sub,
                    "*" => Op::Mul,
                    _ => unreachable!("operator allowlist checked"),
                };
                let left = self.parse_expr(left_id, params, expr_nodes, depth + 1)?;
                let right = self.parse_expr(right_id, params, expr_nodes, depth + 1)?;
                Ok(Expr::Bin(op, Box::new(left), Box::new(right)))
            }
            "unary_expression" => {
                self.mark_node(id)?;
                let fields = self.field_edges(
                    id,
                    &[("operator", 0), ("argument", 1)],
                    "denied_expression_shape",
                )?;
                let op_target = self.edges[fields[0]].tgt;
                let arg_target = self.edges[fields[1]].tgt;
                self.take_operator(op_target, &["-"], "denied_operator")?;
                let arg = self.parse_expr(arg_target, params, expr_nodes, depth + 1)?;
                Ok(Expr::Neg(Box::new(arg)))
            }
            _ => Err(Reject::new(
                "denied_expression_type",
                format!("expression node type `{typ}` is not allowlisted"),
            )),
        }
    }
}

fn parse_literal(token: &str) -> Result<i64, Reject> {
    if token.is_empty() || token.len() > 12 {
        return Err(Reject::new("denied_literal", "literal length out of bounds"));
    }
    if !token.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Reject::new(
            "denied_literal",
            format!("literal `{token}` is not plain decimal"),
        ));
    }
    if token.len() > 1 && token.starts_with('0') {
        return Err(Reject::new(
            "denied_literal",
            "leading zeros are not allowlisted",
        ));
    }
    let value: i64 = token
        .parse()
        .map_err(|_| Reject::new("denied_literal", "literal does not fit i64"))?;
    if value < 0 || value > MAX_LITERAL {
        return Err(Reject::new(
            "denied_literal",
            format!("literal {value} exceeds bound {MAX_LITERAL}"),
        ));
    }
    Ok(value)
}

fn validate_graph(value: &Value) -> Result<Validated, Reject> {
    let mut graph = Graph::from_value(value)?;
    if graph.nodes[0].typ != "program" {
        return Err(Reject::new(
            "denied_program_shape",
            "root node must be program",
        ));
    }
    let schema = graph.nodes[0].attrs.get("schema").and_then(Value::as_str);
    if schema != Some(GRAPH_SCHEMA) {
        return Err(Reject::new(
            "denied_schema",
            format!("root schema must be {GRAPH_SCHEMA}"),
        ));
    }
    graph.mark_node(0)?;
    let root_out = graph.take_out(0)?;
    if root_out.len() != 1 {
        return Err(Reject::new(
            "denied_program_shape",
            "program must contain exactly one declaration",
        ));
    }
    let root_edge = &graph.edges[root_out[0]];
    if root_edge.kind != "child" || edge_ordinal(root_edge)? != 0 {
        return Err(Reject::new(
            "denied_program_shape",
            "program child edge malformed",
        ));
    }
    let fn_id = root_edge.tgt;
    if graph.nodes[fn_id].typ != "function_declaration" {
        return Err(Reject::new(
            "denied_program_shape",
            "only a function declaration is allowlisted",
        ));
    }
    graph.mark_node(fn_id)?;
    let fields = graph.field_edges(
        fn_id,
        &[
            ("child", 0),
            ("name", 1),
            ("parameters", 2),
            ("body", 3),
        ],
        "denied_program_shape",
    )?;
    let function_keyword_id = graph.edges[fields[0]].tgt;
    graph.expect_leaf(
        function_keyword_id,
        "function",
        "function",
        "denied_program_shape",
    )?;

    let name_id = graph.edges[fields[1]].tgt;
    if graph.nodes[name_id].typ != "identifier" {
        return Err(Reject::new(
            "denied_program_shape",
            "function name must be an identifier",
        ));
    }
    graph.mark_node(name_id)?;
    if graph.nodes[name_id].symbol()?.is_some() {
        return Err(Reject::new(
            "denied_program_shape",
            "function name must not be a private binding",
        ));
    }
    if !graph.take_out(name_id)?.is_empty() {
        return Err(Reject::new(
            "denied_program_shape",
            "function name must not have outgoing edges",
        ));
    }

    let params_id = graph.edges[fields[2]].tgt;
    let params = graph.parse_formal_parameters(params_id)?;
    let body_id = graph.edges[fields[3]].tgt;
    let mut expr_nodes = 0usize;
    let expr = graph.parse_statement_block(body_id, &params, &mut expr_nodes)?;

    if let Some(index) = graph.used_nodes.iter().position(|used| !*used) {
        return Err(Reject::new(
            "denied_unused_node",
            format!("node {index} is outside the allowlisted computation"),
        ));
    }
    if let Some(index) = graph.used_edges.iter().position(|used| !*used) {
        return Err(Reject::new(
            "denied_unused_edge",
            format!("edge {index} is outside the allowlisted computation"),
        ));
    }
    Ok(Validated {
        arity: params.len(),
        expr,
        expr_nodes,
    })
}

struct Emitter {
    lines: Vec<String>,
    next: usize,
}

impl Emitter {
    fn emit(&mut self, expr: &Expr) -> usize {
        let id = self.next;
        self.next += 1;
        match expr {
            Expr::Num(value) => {
                self.lines.push(format!("    let t{id}: i64 = {value}i64;"));
            }
            Expr::Param(index) => {
                self.lines.push(format!("    let t{id}: i64 = p[{index}];"));
            }
            Expr::Neg(inner) => {
                let child = self.emit(inner);
                self.lines
                    .push(format!("    let t{id} = t{child}.checked_neg()?;"));
            }
            Expr::Bin(op, left, right) => {
                let lhs = self.emit(left);
                let rhs = self.emit(right);
                let method = match op {
                    Op::Add => "checked_add",
                    Op::Sub => "checked_sub",
                    Op::Mul => "checked_mul",
                };
                self.lines
                    .push(format!("    let t{id} = t{lhs}.{method}(t{rhs})?;"));
            }
        }
        // i64 alone accepts intermediate products that JavaScript would round.
        self.lines.push(format!("    if t{id}.unsigned_abs() > 9_007_199_254_740_991 {{ return None; }}"));
        id
    }
}

fn generate_rust(validated: &Validated) -> String {
    let mut emitter = Emitter {
        lines: Vec::new(),
        next: 0,
    };
    let root = emitter.emit(&validated.expr);
    let arity = validated.arity;
    let mut out = String::new();
    out.push_str("// Generated by generated_pilot from a validated ozagia JS component graph.\n");
    out.push_str("// Source text was not pasted: parameters use canonical p[i] slots,\n");
    out.push_str("// literals were parsed as bounded integers, and operations are checked Rust.\n\n");
    out.push_str(&format!("fn eval(p: &[i64; {arity}]) -> Option<i64> {{\n"));
    for line in &emitter.lines {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(&format!("    Some(t{root})\n}}\n\n"));
    out.push_str("fn main() {\n");
    out.push_str("    use std::io::{self, BufRead, Write};\n");
    out.push_str("    let stdin = io::stdin();\n");
    out.push_str("    let mut out = io::BufWriter::new(io::stdout());\n");
    out.push_str("    for line in stdin.lock().lines() {\n");
    out.push_str("        let line = match line { Ok(v) => v, Err(_) => break };\n");
    out.push_str("        let line = line.trim();\n");
    out.push_str("        if line.is_empty() { continue; }\n");
    out.push_str(&format!("        let mut p = [0i64; {arity}];\n"));
    out.push_str("        let mut count = 0usize;\n");
    out.push_str("        let mut bad = false;\n");
    out.push_str("        for part in line.split_whitespace() {\n");
    out.push_str(&format!("            if count >= {arity} {{ bad = true; break; }}\n"));
    out.push_str("            match part.parse::<i64>() {\n");
    out.push_str("                Ok(v) => { p[count] = v; count += 1; }\n");
    out.push_str("                Err(_) => { bad = true; break; }\n");
    out.push_str("            }\n");
    out.push_str("        }\n");
    out.push_str(&format!("        if bad || count != {arity} {{\n"));
    out.push_str("            writeln!(out, \"bad_input\").unwrap();\n");
    out.push_str("        } else {\n");
    out.push_str("            match eval(&p) {\n");
    out.push_str("                Some(v) => writeln!(out, \"{}\", v).unwrap(),\n");
    out.push_str("                None => writeln!(out, \"overflow\").unwrap(),\n");
    out.push_str("            }\n");
    out.push_str("        }\n");
    out.push_str("    }\n");
    out.push_str("}\n");
    out
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn run(graph_path: &str, out_path: &str) -> Result<String, Reject> {
    let raw = fs::read(graph_path)
        .map_err(|e| Reject::new("io_error", format!("cannot read graph: {e}")))?;
    let value: Value = serde_json::from_slice(&raw)
        .map_err(|e| Reject::new("invalid_json", format!("graph JSON invalid: {e}")))?;
    let validated = validate_graph(&value)?;
    let stats = validated.expr.stats();
    let code = generate_rust(&validated);
    fs::write(out_path, code.as_bytes())
        .map_err(|e| Reject::new("io_error", format!("cannot write output: {e}")))?;
    let summary = serde_json::json!({
        "ok": true,
        "schema": GRAPH_SCHEMA,
        "arity": validated.arity,
        "expression_nodes": validated.expr_nodes,
        "stats": {
            "literals": stats.literals,
            "param_uses": stats.param_uses,
            "add": stats.add,
            "sub": stats.sub,
            "mul": stats.mul,
            "neg": stats.neg,
            "max_expr_depth": stats.max_depth
        },
        "generated_bytes": code.len(),
        "generated_fnv1a64": format!("{:016x}", fnv1a64(code.as_bytes()))
    });
    serde_json::to_string(&summary)
        .map_err(|e| Reject::new("encode_error", format!("summary encode failed: {e}")))
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: generated_pilot <graph.json> <generated.rs>");
        process::exit(1);
    }
    match run(&args[1], &args[2]) {
        Ok(summary) => println!("{summary}"),
        Err(reject) => {
            eprintln!("denied[{}]: {}", reject.code, reject.detail);
            process::exit(2);
        }
    }
}
