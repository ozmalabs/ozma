//! Lower the owned CommonJS graph to typed Rust control flow. All identifier
//! spellings in emitted code are generated from validated graph indices.
mod collection;
mod contract;
mod direct;
mod inference;
mod shared;
mod specialize;
#[cfg(test)]
#[path = "../typed_runtime.rs"]
#[allow(dead_code)]
mod typed_runtime;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
};
type R<T> = Result<T, String>;

// Qualification evidence for the known stream ABI. Only check facts visible
// in the graph. The framing layer supplies two additional syntax errors.
fn verify_trace(facts: &Value, input: &[u8], output: &[u8]) -> R<()> {
    let obs = &facts["observations"];
    let rules = &facts["constraints"];
    let types = obs["result_type_values"].as_array().ok_or("reply types")?;
    let errors = obs["error_code_values"].as_array().ok_or("error codes")?;
    let ops = rules["operations"]["allowed"]
        .as_array()
        .ok_or("op allowlist")?;
    let step = rules["state"]["sequence_rule"]["step"]
        .as_i64()
        .ok_or("sequence step")?;
    let mut seq = 0i64;
    let mut lines = std::str::from_utf8(output).map_err(|_| "encoding")?.lines();
    let first: Value =
        serde_json::from_str(lines.next().ok_or("ready")?).map_err(|_| "ready frame")?;
    if first != json!({"ok":true,"type":"ready","protocol":1}) {
        return Err("startup".into());
    }
    let mut shutdown = false;
    for command in std::str::from_utf8(input)
        .map_err(|_| "input encoding")?
        .lines()
    {
        if shutdown {
            return Err("late command".into());
        }
        let frame: Value = serde_json::from_str(lines.next().ok_or("missing response")?)
            .map_err(|_| "response encoding")?;
        if !types.contains(&frame["type"]) {
            return Err("unexpected response type".into());
        }
        if frame["ok"] == false {
            if frame["type"] != "error"
                || !(errors.contains(&frame["code"])
                    || matches!(frame["code"].as_str(), Some("bad_json" | "empty_line")))
            {
                return Err("unobserved error".into());
            }
            continue;
        }
        let cmd: Value = serde_json::from_str(command).map_err(|_| "invalid input accepted")?;
        if frame["ok"] != true
            || !ops.contains(&cmd["op"])
            || (frame["type"] == "result" && frame["op"] != cmd["op"])
        {
            return Err("operation mismatch".into());
        }
        if let Some(n) = cmd["seq"].as_i64() {
            seq = seq.checked_add(step).ok_or("overflow")?;
            if n != seq {
                return Err("unvalidated sequence".into());
            }
        }
        if frame.get("seq").is_some() && frame["seq"] != seq {
            return Err("reply sequence".into());
        }
        shutdown = frame["type"] == "shutdown";
    }
    if !shutdown || lines.next().is_some() {
        return Err("terminal frame".into());
    }
    Ok(())
}
struct Graph<'a> {
    inferred: Option<Value>,
    nodes: &'a [Value],
    kids: Vec<Vec<usize>>,
    functions: HashMap<String, usize>,
    constants: HashMap<String, usize>,
}
impl<'a> Graph<'a> {
    fn parse(g: &'a Value) -> R<Self> {
        Self::parse_module(g, false)
    }
    fn parse_module(g: &'a Value, esm: bool) -> R<Self> {
        let nodes = g["nodes"].as_array().ok_or("nodes")?;
        if nodes.is_empty()
            || nodes.len() > 8000
            || nodes[0]["type"] != "program"
            || nodes[0]["attrs"]["schema"] != "ozagia.js-component/2"
        {
            return Err("schema or size".into());
        }
        let mut kids = vec![vec![]; nodes.len()];
        let mut bindings = HashMap::new();
        let mut parent = vec![None; nodes.len()];
        for e in g["edges"].as_array().ok_or("edges")? {
            let i = e["src"].as_u64().ok_or("source")? as usize;
            let j = e["tgt"].as_u64().ok_or("target")? as usize;
            if i >= nodes.len() || j >= nodes.len() {
                return Err("endpoint".into());
            }
            if e["type"] == "binds_to" {
                if bindings.insert(i, j).is_some() {
                    return Err("duplicate binding".into());
                }
                continue;
            }
            let a = &nodes[j]["attrs"];
            let field = a["field"].as_str().ok_or("field")?;
            if i >= j
                || parent[j].replace(i).is_some()
                || e["attrs"]["ordinal"] != a["ordered"]
                || e["type"] != if field.is_empty() { "child" } else { field }
            {
                return Err("tree".into());
            }
            kids[i].push(j);
        }
        let mut depth = vec![0; nodes.len()];
        for (i, n) in nodes.iter().enumerate() {
            if i > 0 {
                depth[i] = depth[parent[i].ok_or("orphan")?] + 1;
            }
            if depth[i] > 80 || n["id"] != i || !n["attrs"]["named"].is_boolean() {
                return Err("metadata".into());
            }
            kids[i].sort_unstable();
            for (ord, &j) in kids[i].iter().enumerate() {
                if nodes[j]["attrs"]["ordered"] != ord {
                    return Err("order".into());
                }
            }
            if let Some(t) = n["attrs"]["symbol"].as_u64() {
                let t = t as usize;
                if n["type"] != "identifier"
                    || t >= nodes.len()
                    || nodes[t]["attrs"]["symbol"] != t
                    || nodes[t]["attrs"]["private"] != true
                    || (t != i && bindings.remove(&i) != Some(t))
                {
                    return Err("binding".into());
                }
            }
            if n["attrs"]["named"] == false
                && (!kids[i].is_empty()
                    || n["type"] != n["attrs"]["token"]
                    || !(esm && matches!(n["type"].as_str(), Some("export" | "as" | "=>")))
                        && !matches!(
                            n["type"].as_str(),
                            Some(
                                "!" | "!=="
                                    | "&"
                                    | "&&"
                                    | "'"
                                    | "\""
                                    | "("
                                    | ")"
                                    | "*"
                                    | "+"
                                    | "++"
                                    | ","
                                    | "-"
                                    | "."
                                    | "/"
                                    | ":"
                                    | ";"
                                    | "<"
                                    | "<="
                                    | "="
                                    | "==="
                                    | ">="
                                    | "["
                                    | "]"
                                    | "^="
                                    | "for"
                                    | "function"
                                    | "if"
                                    | "new"
                                    | "return"
                                    | "typeof"
                                    | "var"
                                    | "while"
                                    | "{"
                                    | "||"
                                    | "}"
                            )
                        ))
            {
                return Err("token".into());
            }
        }
        if !bindings.is_empty() {
            return Err("unconsumed binding".into());
        }
        Ok(Self {
            inferred: None,
            nodes,
            kids,
            functions: HashMap::new(),
            constants: HashMap::new(),
        })
    }
    fn k(&self, i: usize) -> &str {
        self.nodes[i]["type"].as_str().unwrap_or("")
    }
    fn tok(&self, i: usize) -> R<&str> {
        self.nodes[i]["attrs"]["token"]
            .as_str()
            .ok_or_else(|| format!("missing token {i}"))
    }
    fn sym(&self, i: usize) -> R<usize> {
        self.nodes[i]["attrs"]["symbol"]
            .as_u64()
            .map(|t| t as usize)
            .ok_or_else(|| format!("not local {i}"))
    }
    fn named(&self, i: usize) -> Vec<usize> {
        self.kids[i]
            .iter()
            .copied()
            .filter(|&j| self.nodes[j]["attrs"]["named"] == true)
            .collect()
    }
    fn parts<const N: usize>(&self, i: usize) -> R<[usize; N]> {
        self.named(i).try_into().map_err(|_| format!("arity {i}"))
    }
    fn op(&self, i: usize) -> R<&str> {
        let j = self.kids[i]
            .iter()
            .find(|&&j| self.nodes[j]["attrs"]["field"] == "operator")
            .ok_or("operator")?;
        self.tok(*j)
    }
    fn params(&self, i: usize) -> R<Vec<usize>> {
        self.named(i)
            .into_iter()
            .map(|p| {
                let [x] = self.parts(p)?;
                self.sym(x)
            })
            .collect()
    }
    fn text(&self, i: usize) -> R<&str> {
        let [x] = self.parts(i)?;
        if !matches!(self.k(x), "string_fragment" | "regex_pattern") {
            return Err("escaped text".into());
        }
        self.tok(x)
    }
    fn expr(&self, i: usize) -> R<String> {
        Ok(match self.k(i) {
            "identifier" => {
                if let Ok(t) = self.sym(i) {
                    format!("v{t}.clone()")
                } else {
                    let j = self
                        .constants
                        .get(self.tok(i)?)
                        .ok_or_else(|| format!("unbound {i}"))?;
                    format!("constant{j}()")
                }
            }
            "undefined" => "V::U".into(),
            "null" => "V::Null".into(),
            "true" => "V::Bool(true)".into(),
            "false" => "V::Bool(false)".into(),
            "number" => {
                let t = self.tok(i)?;
                if let Some(hex) = t.strip_prefix("0x").and_then(|v| v.strip_suffix('n')) {
                    format!(
                        "V::Big({})",
                        u64::from_str_radix(hex, 16).map_err(|_| "bigint")?
                    )
                } else {
                    let n = t.parse::<i64>().map_err(|_| "integer")?;
                    if !(0..=9007199254740991).contains(&n) || n.to_string() != t {
                        return Err("number domain".into());
                    }
                    format!("V::Num({n})")
                }
            }
            "string" => format!("s({:?})", self.text(i)?),
            "regex" if self.text(i)? == "^[A-Za-z0-9_.-]{1,32}$" && self.kids[i].len() == 3 => {
                format!("pattern({:?})", self.text(i)?)
            }
            "array" if self.kids[i].len() == 2 => "arr(vec![])".into(),
            "object" => {
                if self.proven("rows", i) {
                    let [first, second] = self.parts(i)?;
                    let [key, value] = self.parts(first)?;
                    let [ver, version] = self.parts(second)?;
                    if self.tok(key)? != "value" || self.tok(ver)? != "version" {
                        return Err("row layout".into());
                    }
                    return Ok(format!(
                        "typed_row({},{})",
                        self.expr(value)?,
                        self.expr(version)?
                    ));
                }
                let mut pairs = vec![];
                let mut keys = BTreeSet::new();
                for p in self.named(i) {
                    let [key, val] = self.parts(p)?;
                    let k = self.tok(key)?;
                    if self.k(p) != "pair"
                        || self.k(key) != "property_identifier"
                        || !keys.insert(k)
                        || k == "__proto__"
                    {
                        return Err("object key".into());
                    }
                    pairs.push(format!("({k:?},{})", self.expr(val)?))
                }
                if self.inferred.is_some()
                    && (keys.contains("reply")
                        || keys.contains("ok")
                        || keys.contains("key") && keys.contains("version"))
                {
                    format!("V::Record(std::rc::Rc::new([{}]))", pairs.join(","))
                } else {
                    format!("obj(vec![{}])", pairs.join(","))
                }
            }
            "parenthesized_expression" => {
                let [v] = self.parts(i)?;
                self.expr(v)?
            }
            "member_expression" => {
                let [v, k] = self.parts(i)?;
                format!("get({},{:?})", self.expr(v)?, self.tok(k)?)
            }
            "subscript_expression" => {
                let [a, b] = self.parts(i)?;
                format!("index({},{})", self.expr(a)?, self.expr(b)?)
            }
            "new_expression" => {
                let [ctor, args] = self.parts(i)?;
                if self.tok(ctor)? != "Map" || !self.named(args).is_empty() {
                    return Err("constructor".into());
                }
                "map()".into()
            }
            "unary_expression" => {
                let [a] = self.parts(i)?;
                let op = self.op(i)?;
                if !matches!(op, "!" | "-" | "typeof") {
                    return Err("unary".into());
                }
                format!("unary({op:?},{})", self.expr(a)?)
            }
            "binary_expression" => {
                if self.inferred.is_some() {
                    if let Some(code) = self.row_text(i) {
                        return Ok(code);
                    }
                }
                let [a, b] = self.parts(i)?;
                let (left, right) = (self.expr(a)?, self.expr(b)?);
                let op = self.op(i)?;
                match op {
                    "+" if self.proven("increments",i) && self.k(b)=="number" && self.tok(b)?=="1" => format!("match {left} {{ V::Num(n) if (0..9007199254740991).contains(&n) => V::Num(n+1), _=>panic!(\"increment outside inferred range\") }}"),
                    "&&" | "||" => format!(
                        "{{let tmp={left};if truth(&tmp)=={}{{{right}}}else{{tmp}}}}",
                        op == "&&"
                    ),
                    "+" | "*" | "&" | "<" | "<=" | ">=" | "===" | "!==" => {
                        format!("binary({op:?},{left},{right})")
                    }
                    _ => return Err("binary".into()),
                }
            }
            "call_expression" => self.call(i)?,
            _ => return Err(format!("unsupported expression {} at {i}", self.k(i))),
        })
    }
    fn call(&self, i: usize) -> R<String> {
        let [callee, args] = self.parts(i)?;
        if self.inferred.is_some() && self.k(callee) == "member_expression" {
            let [base, key] = self.parts(callee)?;
            if self.k(base) == "identifier"
                && self.tok(base).ok() == Some("Number")
                && self.tok(key)? == "isSafeInteger"
            {
                let [arg] = self.parts(args)?;
                let slot = self.sym(arg)?;
                return Ok(format!(
                    "V::Bool(matches!(&v{slot}, V::Num(-9007199254740991..=9007199254740991)))"
                ));
            }
            if self.k(base) == "identifier"
                && self.tok(base).ok() == Some("Array")
                && self.tok(key)? == "isArray"
            {
                let [arg] = self.parts(args)?;
                let slot = self.sym(arg)?;
                return Ok(format!("V::Bool(matches!(&v{slot}, V::Arr(_)))"));
            }
            if self.tok(key)? == "set" {
                let [arg, row] = self.parts(args)?;
                if !self.proven("rows", row) {
                    return Err("unproven record layout".into());
                }
                let receiver = self.expr(base)?;
                let key = self.expr(arg)?;
                let value = self.expr(row)?;
                return Ok(format!("{{let receiver={receiver};let (V::Map(rows),V::Str(key),V::Row(row))=(&receiver,{key},{value}) else {{panic!(\"typed insertion domain\")}};rows.borrow_mut().insert(key,row);receiver}}"));
            }
            if matches!(self.tok(key)?, "get" | "has" | "delete") {
                let [arg] = self.parts(args)?;
                let method = self.tok(key)?;
                let target = self.expr(base)?;
                let lookup = if self.k(arg) == "identifier" {
                    format!("&v{}", self.sym(arg)?)
                } else {
                    format!("&{}", self.expr(arg)?)
                };
                let op = match method {
                    "get" => "rows.borrow().get(key).copied().map(V::Row).unwrap_or(V::U)",
                    "delete" => "V::Bool(rows.borrow_mut().remove(key).is_some())",
                    _ => "V::Bool(rows.borrow().contains_key(key))",
                };
                return Ok(format!("{{let receiver={target};let (V::Map(rows),V::Str(key))=(&receiver,{lookup}) else {{panic!(\"keyed access domain\")}};let result={op};result}}"));
            }
        }
        let values = self
            .named(args)
            .into_iter()
            .map(|j| self.expr(j))
            .collect::<R<Vec<_>>>()?
            .join(",");
        if self.k(callee) == "identifier" {
            let name = self.tok(callee)?;
            if name == "BigInt" {
                return Ok(format!("builtin(\"BigInt\",vec![{values}])"));
            }
            let target = self.functions.get(name).ok_or("external call")?;
            return Ok(format!("f{target}({values})"));
        }
        if self.k(callee) != "member_expression" {
            return Err("callee".into());
        }
        let [base, key] = self.parts(callee)?;
        let name = self.tok(key)?;
        if let Ok(global) = self.tok(base) {
            let path = format!("{global}.{name}");
            if matches!(path.as_str(), "Array.isArray" | "Number.isSafeInteger") {
                return Ok(format!("builtin({path:?},vec![{values}])"));
            }
        }
        if !matches!(
            name,
            "push" | "sort" | "get" | "set" | "has" | "delete" | "charCodeAt" | "toString" | "test"
        ) {
            return Err(format!("method {name}"));
        }
        Ok(format!(
            "method({},{name:?},vec![{values}])",
            self.expr(base)?
        ))
    }
    fn block(&self, i: usize) -> R<String> {
        if self.k(i) != "statement_block" {
            return Err("block".into());
        }
        let statements = self.named(i);
        if self.inferred.is_some() {
            self.check_iteration_order(&statements)?;
        }
        statements.into_iter().map(|j| self.stmt(j)).collect()
    }
    fn stmt(&self, i: usize) -> R<String> {
        let line = match self.k(i) {
            "variable_declaration" => {
                let [decl] = self.parts(i)?;
                let [x, val] = self.parts(decl)?;
                format!("v{}={};", self.sym(x)?, self.expr(val)?)
            }
            "expression_statement" => {
                let [x] = self.parts(i)?;
                return self.stmt(x);
            }
            "return_statement" => {
                let [x] = self.parts(i)?;
                format!("return {};", self.expr(x)?)
            }
            "if_statement" => {
                let [cond, body] = self.parts(i)?;
                if self.inferred.is_some() {
                    return Ok(format!(
                        "// graph node {i}\nif {}{{{}}}\n",
                        self.condition(cond)?,
                        self.block(body)?
                    ));
                }
                format!("if truth(&{}){{{}}}", self.expr(cond)?, self.block(body)?)
            }
            "for_statement" => {
                if self.inferred.is_some() {
                    if let Some(code) = self.rolling_loop(i) {
                        return Ok(code);
                    }
                    if let Some(code) = self.indexed_loop(i) {
                        return code;
                    }
                }
                let [init, cond, inc, body] = self.parts(i)?;
                format!(
                    "{}while truth(&{}){{tick();{}{}}}",
                    self.stmt(init)?,
                    self.expr(cond)?,
                    self.block(body)?,
                    self.stmt(inc)?
                )
            }
            "while_statement" => {
                let [cond, body] = self.parts(i)?;
                format!(
                    "while truth(&{}){{tick();{}}}",
                    self.expr(cond)?,
                    self.block(body)?
                )
            }
            "update_expression" if self.op(i)? == "++" => {
                let [x] = self.parts(i)?;
                let v = self.sym(x)?;
                format!("v{v}=binary(\"+\",v{v}.clone(),V::Num(1));")
            }
            "assignment_expression" | "augmented_assignment_expression" => {
                let [x, rhs] = self.parts(i)?;
                let r = self.expr(rhs)?;
                if self.k(i) == "augmented_assignment_expression" {
                    if self.op(i)? != "^=" {
                        return Err("assignment".into());
                    }
                    let v = self.sym(x)?;
                    format!("v{v}=binary(\"^\",v{v}.clone(),{r});")
                } else if self.k(x) == "member_expression" {
                    let [base, key] = self.parts(x)?;
                    format!("put({},{:?},{r});", self.expr(base)?, self.tok(key)?)
                } else {
                    format!("v{}={r};", self.sym(x)?)
                }
            }
            "call_expression" => {
                let [callee, args] = self.parts(i)?;
                let [base, key] = self.parts(callee)?;
                if self.tok(key)? == "forEach" {
                    let [callback] = self.parts(args)?;
                    if self.k(callback) != "function_expression" {
                        return Err("callback".into());
                    }
                    let [params, body] = self.parts(callback)?;
                    let p = self.params(params)?;
                    if p.len() != 2 {
                        return Err("callback parameters".into());
                    }
                    let [statement] = self.parts(body)?;
                    let [call] = self.parts(statement)?;
                    let [method, push_args] = self.parts(call)?;
                    let [collection, prop] = self.parts(method)?;
                    if self.k(call) != "call_expression" || self.tok(prop)? != "push" {
                        return Err("callback body".into());
                    }
                    if self.inferred.is_some() {
                        let [arg] = self.parts(push_args)?;
                        if self.sym(arg)? != p[1] {
                            return Err("unspecialized callback".into());
                        }
                        return Ok(format!(
                            "// graph node {i}: collect only keys\ncollect_keys({}, &v{});\n",
                            self.expr(base)?,
                            self.sym(collection)?
                        ));
                    }
                    format!(
                        "for (v{},v{}) in entries({}){{tick();{}}}",
                        p[0],
                        p[1],
                        self.expr(base)?,
                        self.block(body)?
                    )
                } else {
                    format!("{};", self.expr(i)?)
                }
            }
            _ => return Err(format!("unsupported statement {} at {i}", self.k(i))),
        };
        Ok(format!("// graph node {i}\n{line}\n"))
    }
    fn generate(mut self) -> R<String> {
        let mut out = String::from(
            "#![allow(unused_mut,unused_assignments,unused_variables,unreachable_code)]\n",
        );
        out.push_str(if self.inferred.is_some() {
            include_str!("../typed_runtime.rs")
        } else {
            include_str!("../runtime.rs")
        });
        out.push_str("\nthread_local!{static STEPS:std::cell::Cell<u64>=const{std::cell::Cell::new(0)};}\nfn tick(){STEPS.with(|x|{assert!(x.get()<100_000_000);x.set(x.get()+1);});}\n");
        let items = self.named(0);
        let mut exports = HashMap::new();
        for (pos, &i) in items.iter().enumerate() {
            match self.k(i) {
                "variable_declaration" => {
                    let [d] = self.parts(i)?;
                    let [x, val] = self.parts(d)?;
                    if !matches!(self.k(val), "number" | "unary_expression" | "regex") {
                        return Err("global initializer".into());
                    }
                    let name = self.tok(x)?.to_owned();
                    let expr = self.expr(val)?;
                    if self.constants.insert(name, x).is_some() {
                        return Err("duplicate constant".into());
                    }
                    out.push_str(&format!("fn constant{x}()->V{{{expr}}}\n"))
                }
                "function_declaration" => {
                    let [name, _, _] = self.parts(i)?;
                    if self
                        .functions
                        .insert(self.tok(name)?.to_owned(), i)
                        .is_some()
                    {
                        return Err("duplicate function".into());
                    }
                }
                "expression_statement" if pos == 0 => {
                    let [directive] = self.parts(i)?;
                    if self.text(directive)? != "use strict" {
                        return Err("directive".into());
                    }
                }
                "expression_statement" if pos + 1 == items.len() => {
                    let [a] = self.parts(i)?;
                    let [lhs, rhs] = self.parts(a)?;
                    let [module, prop] = self.parts(lhs)?;
                    if self.k(a) != "assignment_expression"
                        || self.tok(module)? != "module"
                        || self.tok(prop)? != "exports"
                        || self.k(rhs) != "object"
                    {
                        return Err("exports".into());
                    }
                    for p in self.named(rhs) {
                        let [k, v] = self.parts(p)?;
                        let f = self.functions.get(self.tok(v)?).ok_or("export function")?;
                        if exports.insert(self.tok(k)?.to_owned(), *f).is_some() {
                            return Err("duplicate export".into());
                        }
                    }
                }
                _ => return Err("module shape".into()),
            }
        }
        // Reject recursion, including mutual recursion. A loop budget alone
        // would not protect Rust's call stack from a cyclic call graph.
        let mut unresolved = BTreeSet::new();
        let mut calls = HashMap::new();
        for &id in self.functions.values() {
            let mut pending = vec![id];
            let mut dependencies = BTreeSet::new();
            while let Some(x) = pending.pop() {
                if self.k(x) == "call_expression" {
                    let [callee, _] = self.parts(x)?;
                    if self.k(callee) == "identifier" {
                        if let Some(target) = self.functions.get(self.tok(callee)?) {
                            dependencies.insert(*target);
                        }
                    }
                }
                pending.extend(self.named(x));
            }
            unresolved.insert(id);
            calls.insert(id, dependencies);
        }
        for _ in 0..32 {
            let prior = unresolved.clone();
            unresolved.retain(|id| !calls[id].is_disjoint(&prior));
            if unresolved.is_empty() {
                break;
            }
        }
        if !unresolved.is_empty() {
            return Err("recursive or deep calls".into());
        }
        for i in items {
            if self.k(i) != "function_declaration" {
                continue;
            }
            let [_, params, body] = self.parts(i)?;
            let args = self
                .params(params)?
                .iter()
                .map(|n| format!("mut v{n}:V"))
                .collect::<Vec<_>>()
                .join(",");
            out.push_str(&format!("fn f{i}({args})->V{{\ntick();\n"));
            let mut pending = vec![body];
            let mut vars = BTreeSet::new();
            while let Some(x) = pending.pop() {
                if self.k(x) == "variable_declarator" {
                    let [id, _] = self.parts(x)?;
                    vars.insert(self.sym(id)?);
                }
                pending.extend(self.named(x));
            }
            for v in vars {
                out.push_str(&format!("let mut v{v}=V::U;\n"))
            }
            out.push_str(&self.block(body)?);
            out.push_str("V::U}\n");
        }
        let init = exports.get("initialState").ok_or("init export")?;
        let step = exports.get("reduce").ok_or("step export")?;
        let err = self.functions.get("errorReply").ok_or("frame error")?;
        out.push_str(&format!(
            "use f{init} as init;use f{step} as step;use f{err} as bad_frame;\n"
        ));
        out.push_str(include_str!("../stream.rs"));
        Ok(out)
    }
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next().ok_or("graph path")?;
    if first == "--trace" {
        let read =
            |arg: Option<std::ffi::OsString>| -> Result<Vec<u8>, Box<dyn std::error::Error>> {
                Ok(fs::read(arg.ok_or("trace path")?)?)
            };
        let facts: Value = serde_json::from_slice(&read(args.next())?)?;
        verify_trace(&facts, &read(args.next())?, &read(args.next())?)?;
        return Ok(());
    }
    if first == "--verify" {
        let folder = std::path::PathBuf::from(args.next().ok_or("package")?);
        let manifest = fs::read(folder.join("manifest.json"))?;
        let pin = args.next().ok_or("independent manifest pin")?;
        if format!("{:x}", Sha256::digest(&manifest)) != pin.to_str().ok_or("pin")? {
            return Err("manifest changed".into());
        }
        let meta: Value = serde_json::from_slice(&manifest)?;
        if meta["schema"] != "ozma.derived-worker/1" || meta["approved"] != false {
            return Err("unexpected candidate metadata".into());
        }
        for name in [
            "worker.js",
            "reducer.js",
            "worker.rs",
            "graph.json",
            "Cargo.lock",
            "runtime.rs",
            "stream.rs",
            "derived_worker",
            "generator",
            "Cargo.toml",
            "contract.json",
        ] {
            let data = fs::read(folder.join(name))?;
            if meta["pins"][name] != format!("{:x}", Sha256::digest(&data)) {
                return Err(format!("artifact changed: {name}").into());
            }
        }
        let graph: Value = serde_json::from_slice(&fs::read(folder.join("graph.json"))?)?;
        if Graph::parse(&graph)?.generate()? != fs::read_to_string(folder.join("worker.rs"))?
            || contract::derive(&graph)?
                != serde_json::from_slice::<Value>(&fs::read(folder.join("contract.json"))?)?
        {
            return Err("reproduction mismatch".into());
        }
        println!("verified candidate; no execution grant");
        return Ok(());
    }
    let raw = fs::read(first)?;
    if raw.len() > 4_194_304 {
        return Err("size".into());
    }
    let graph: Value = serde_json::from_slice(&raw)?;
    let output = args.next().ok_or("output path")?;
    let mode = args.next();
    if mode.as_deref() == Some(std::ffi::OsStr::new("--collection")) {
        let program = Graph::parse_module(&graph, true)?;
        let report = collection::generate(&program, std::path::Path::new(&output))?;
        println!(
            "{}",
            json!({"graph_sha256":format!("{:x}",Sha256::digest(&raw)),"catalog":report})
        );
        return Ok(());
    }
    if let Some(flag @ ("--shared" | "--shared-block")) = mode.as_deref().and_then(|x| x.to_str()) {
        let program = Graph::parse_module(&graph, true)?;
        let report = shared::generate(
            &program,
            std::path::Path::new(&output),
            flag == "--shared-block",
        )?;
        println!(
            "{}",
            json!({"graph_sha256":format!("{:x}",Sha256::digest(&raw)),"catalog":report})
        );
        return Ok(());
    }
    let mut program = Graph::parse(&graph)?;
    let evidence = contract::derive(&graph)?;
    let facts = match mode.as_deref().and_then(|s| s.to_str()) {
        None => Value::Null,
        Some("--typed" | "--direct") => {
            let mut facts = inference::infer(&graph, &evidence)?;
            // Field constraints form a set. Keep its serialized evidence stable
            // across processes even when lookup tables use randomized hashes.
            let fields = facts["evidence"]["safe_integer"]["fields"]
                .as_array_mut()
                .ok_or("missing field constraints")?;
            fields.sort_by(|a, b| a["field"].as_str().cmp(&b["field"].as_str()));
            if facts["rows"].as_array().is_none_or(|a| a.is_empty()) {
                return Err("no typed row evidence".into());
            }
            program.inferred = Some(facts.clone());
            facts
        }
        _ => return Err("unknown generation mode".into()),
    };
    if mode.as_deref() == Some(std::ffi::OsStr::new("--direct")) {
        let files = program.direct()?;
        program.generate()?;
        fs::create_dir_all(&output)?;
        let mut pins = std::collections::BTreeMap::new();
        for (name, code) in files {
            fs::write(std::path::Path::new(&output).join(name), &code)?;
            pins.insert(name, format!("{:x}", Sha256::digest(code.as_bytes())));
        }
        println!(
            "{}",
            json!({"graph_sha256":format!("{:x}",Sha256::digest(&raw)),"sources":pins,"inference":facts})
        );
        return Ok(());
    }
    let code = program.generate()?;
    fs::write(output, &code)?;
    println!(
        "{}",
        json!({"graph_sha256":format!("{:x}",Sha256::digest(&raw)),"rust_sha256":format!("{:x}",Sha256::digest(code.as_bytes())),"contract":evidence,"inference":facts})
    );
    Ok(())
}
