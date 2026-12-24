//! Sound, syntax-only inference of stable row records and guarded integer steps.
//!
//! The analysis deliberately uses only graph edges and lexical symbol IDs.  It
//! does not evaluate JavaScript and it does not rely on fixture node numbers.
//! Anything outside the checked shape (mutations, aliasing, unknown arithmetic,
//! unguarded +1, unstable object keys) is rejected instead of guessed.

#![allow(dead_code)]

use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

type R<T> = Result<T, String>;

struct Model<'a> {
    nodes: &'a [Value],
    kids: Vec<Vec<usize>>,
    binds: Vec<Option<usize>>,
    parents: Vec<Option<usize>>,
    edge_count: usize,
}

impl<'a> Model<'a> {
    fn parse(g: &'a Value) -> R<Self> {
        let nodes = g["nodes"].as_array().ok_or("nodes")?;
        if nodes.is_empty()
            || nodes.len() > 8000
            || nodes[0]["type"] != "program"
            || nodes[0]["attrs"]["schema"] != "ozagia.js-component/2"
        {
            return Err("schema or size".into());
        }
        let edges = g["edges"].as_array().ok_or("edges")?;
        let mut kids = vec![Vec::new(); nodes.len()];
        let mut bindings: Vec<Option<usize>> = vec![None; nodes.len()];
        let mut parents = vec![None; nodes.len()];
        for e in edges {
            let i = e["src"].as_u64().ok_or("source")? as usize;
            let j = e["tgt"].as_u64().ok_or("target")? as usize;
            if i >= nodes.len() || j >= nodes.len() {
                return Err("endpoint".into());
            }
            if e["type"] == "binds_to" {
                if bindings[i].replace(j).is_some() {
                    return Err("duplicate binding".into());
                }
                continue;
            }
            let a = &nodes[j]["attrs"];
            let field = a["field"].as_str().ok_or("field")?;
            if i >= j
                || parents[j].replace(i).is_some()
                || e["attrs"]["ordinal"] != a["ordered"]
                || e["type"] != if field.is_empty() { "child" } else { field }
            {
                return Err("tree".into());
            }
            kids[i].push(j);
        }
        let mut depth = vec![0usize; nodes.len()];
        for (i, n) in nodes.iter().enumerate() {
            if i > 0 {
                let p = parents[i].ok_or("orphan")?;
                depth[i] = depth[p] + 1;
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
                    || (t != i && bindings[i] != Some(t))
                {
                    return Err("binding".into());
                }
            } else if bindings[i].is_some() {
                return Err("binding target".into());
            }
            if n["attrs"]["named"] == false
                && (!kids[i].is_empty() || n["type"] != n["attrs"]["token"])
            {
                return Err("token".into());
            }
        }
        Ok(Self {
            nodes,
            kids,
            binds: bindings,
            parents,
            edge_count: edges.len(),
        })
    }

    fn k(&self, i: usize) -> &str {
        self.nodes[i]["type"].as_str().unwrap_or("")
    }
    fn tok(&self, i: usize) -> Option<&str> {
        self.nodes[i]["attrs"]["token"].as_str()
    }
    fn sym(&self, i: usize) -> Option<usize> {
        self.nodes[i]["attrs"]["symbol"]
            .as_u64()
            .map(|v| v as usize)
    }
    fn named(&self, i: usize) -> Vec<usize> {
        self.kids[i]
            .iter()
            .copied()
            .filter(|&j| self.nodes[j]["attrs"]["named"] == true)
            .collect()
    }
    fn field_kid(&self, i: usize, field: &str) -> Option<usize> {
        self.kids[i]
            .iter()
            .copied()
            .find(|&j| self.nodes[j]["attrs"]["field"] == field)
    }
    fn unparen(&self, mut i: usize) -> usize {
        let mut n = 0;
        while self.k(i) == "parenthesized_expression" && n < 32 {
            match self.named(i).into_iter().next() {
                Some(j) => {
                    i = j;
                    n += 1;
                }
                None => break,
            }
        }
        i
    }
    fn op(&self, i: usize) -> Option<&str> {
        let j = self.kids[i]
            .iter()
            .copied()
            .find(|&j| self.nodes[j]["attrs"]["field"] == "operator")?;
        self.tok(j)
    }
    fn op_node(&self, i: usize) -> Option<usize> {
        self.kids[i]
            .iter()
            .copied()
            .find(|&j| self.nodes[j]["attrs"]["field"] == "operator")
    }
    fn string_val(&self, i: usize) -> Option<String> {
        let i = self.unparen(i);
        if self.k(i) != "string" {
            return None;
        }
        let mut out = String::new();
        let mut found = false;
        for j in self.named(i) {
            if self.k(j) == "string_fragment" {
                out.push_str(self.tok(j)?);
                found = true;
            }
        }
        found.then_some(out)
    }
    fn int_lit(&self, i: usize) -> Option<i64> {
        let i = self.unparen(i);
        match self.k(i) {
            "number" => {
                let t = self.tok(i)?;
                if t.ends_with('n') || t.starts_with("0x") || t.starts_with("0X") {
                    return None;
                }
                let n = t.parse::<i64>().ok()?;
                (n.to_string() == t).then_some(n)
            }
            "unary_expression" if self.op(i) == Some("-") => {
                let n = self.named(i);
                if n.len() != 1 {
                    return None;
                }
                self.int_lit(n[0])?.checked_neg()
            }
            _ => None,
        }
    }
    fn member_parts(&self, i: usize) -> R<(usize, usize)> {
        let base = self.field_kid(i, "object").ok_or("member object")?;
        let prop = self.field_kid(i, "property").ok_or("member property")?;
        Ok((base, prop))
    }
    fn call_parts(&self, i: usize) -> R<(usize, usize)> {
        let callee = self.field_kid(i, "function").ok_or("call function")?;
        let args = self.field_kid(i, "arguments").ok_or("call arguments")?;
        Ok((callee, args))
    }
    fn binary_parts(&self, i: usize) -> R<(usize, usize)> {
        let l = self.field_kid(i, "left").ok_or("binary left")?;
        let r = self.field_kid(i, "right").ok_or("binary right")?;
        Ok((l, r))
    }
    fn assign_parts(&self, i: usize) -> R<(usize, usize)> {
        let l = self.field_kid(i, "left").ok_or("assign left")?;
        let r = self.field_kid(i, "right").ok_or("assign right")?;
        Ok((l, r))
    }
    fn expr_path(&self, i: usize) -> Option<(Option<usize>, Option<String>, Vec<String>)> {
        let i = self.unparen(i);
        match self.k(i) {
            "identifier" => Some((self.sym(i), self.tok(i).map(|s| s.to_owned()), vec![])),
            "member_expression" => {
                let (base, prop) = self.member_parts(i).ok()?;
                let (sym, tok, mut props) = self.expr_path(base)?;
                props.push(self.tok(prop)?.to_owned());
                Some((sym, tok, props))
            }
            _ => None,
        }
    }
    fn is_state_member(&self, i: usize, state_sym: usize, field: &str) -> bool {
        let i = self.unparen(i);
        if self.k(i) != "member_expression" {
            return false;
        }
        let Ok((base, prop)) = self.member_parts(i) else {
            return false;
        };
        let base = self.unparen(base);
        self.k(base) == "identifier"
            && self.sym(base) == Some(state_sym)
            && self.k(prop) == "property_identifier"
            && self.tok(prop) == Some(field)
    }
    fn is_descendant(&self, node: usize, ancestor: usize) -> bool {
        let mut cur = Some(node);
        let mut steps = 0;
        while let Some(x) = cur {
            if x == ancestor {
                return true;
            }
            if steps > self.nodes.len() {
                return false;
            }
            cur = self.parents[x];
            steps += 1;
        }
        false
    }
    fn function_parts(&self, fid: usize) -> R<(usize, usize, usize)> {
        if self.k(fid) != "function_declaration" {
            return Err(format!("not a function declaration: {fid}"));
        }
        let n = self.named(fid);
        let params = n
            .iter()
            .copied()
            .find(|&j| self.k(j) == "formal_parameters")
            .ok_or("function parameters")?;
        let body = n
            .iter()
            .copied()
            .find(|&j| self.k(j) == "statement_block")
            .ok_or("function body")?;
        let name = n
            .first()
            .copied()
            .filter(|&j| self.k(j) == "identifier")
            .ok_or("function name")?;
        Ok((name, params, body))
    }
    fn param_symbols(&self, params: usize) -> R<Vec<usize>> {
        let mut out = Vec::new();
        for p in self.named(params) {
            if self.k(p) != "required_parameter" {
                continue;
            }
            let pn = self.named(p);
            if pn.len() != 1 || self.k(pn[0]) != "identifier" {
                return Err("parameter shape".into());
            }
            out.push(self.sym(pn[0]).unwrap_or(pn[0]));
        }
        Ok(out)
    }
    fn simple_key(&self, expr: usize) -> Option<String> {
        let e = self.unparen(expr);
        match self.k(e) {
            "identifier" => {
                if let Some(s) = self.sym(e) {
                    Some(format!("sym:{s}"))
                } else {
                    self.tok(e).map(|t| format!("global:{t}"))
                }
            }
            "member_expression" => {
                let (b, p) = self.member_parts(e).ok()?;
                Some(format!("{}.{}", self.simple_key(b)?, self.tok(p)?))
            }
            _ => None,
        }
    }
    fn literal_value(&self, expr: usize) -> Option<Lit> {
        let e = self.unparen(expr);
        match self.k(e) {
            "string" => Some(Lit::Str(self.string_val(e)?)),
            "number" => Some(Lit::Num(self.int_lit(e)?)),
            "undefined" => Some(Lit::Undefined),
            "null" => Some(Lit::Null),
            "true" => Some(Lit::Bool(true)),
            "false" => Some(Lit::Bool(false)),
            "unary_expression" if self.op(e) == Some("-") => {
                let n = self.named(e);
                if n.len() == 1 {
                    if let Some(Lit::Num(v)) = self.literal_value(n[0]) {
                        return v.checked_neg().map(Lit::Num);
                    }
                }
                None
            }
            _ => None,
        }
    }
    fn atom_of_comparison(&self, expr: usize) -> Option<Atom> {
        let e = self.unparen(expr);
        if self.k(e) != "binary_expression" {
            return None;
        }
        let op = self.op(e)?;
        if !matches!(op, "===" | "!==" | "==" | "!=") {
            return None;
        }
        let (l, r) = self.binary_parts(e).ok()?;
        let eq = matches!(op, "===" | "==");
        let lk = self.simple_key(l);
        let rk = self.simple_key(r);
        let lv = self.literal_value(l);
        let rv = self.literal_value(r);
        if let (Some(key), Some(lit)) = (lk, rv) {
            return Some(Atom { key, eq, lit });
        }
        if let (Some(lit), Some(key)) = (lv, rk) {
            return Some(Atom { key, eq, lit });
        }
        None
    }
    fn truth_under(&self, expr: usize, knowledge: &[Atom]) -> Option<bool> {
        let e = self.unparen(expr);
        match self.k(e) {
            "unary_expression" if self.op(e) == Some("!") => {
                let n = self.named(e);
                if n.len() == 1 {
                    return self.truth_under(n[0], knowledge).map(|b| !b);
                }
                None
            }
            "binary_expression" => {
                let op = self.op(e)?;
                let (l, r) = self.binary_parts(e).ok()?;
                match op {
                    "&&" => match (
                        self.truth_under(l, knowledge),
                        self.truth_under(r, knowledge),
                    ) {
                        (Some(false), _) | (_, Some(false)) => Some(false),
                        (Some(true), Some(true)) => Some(true),
                        _ => None,
                    },
                    "||" => match (
                        self.truth_under(l, knowledge),
                        self.truth_under(r, knowledge),
                    ) {
                        (Some(true), _) | (_, Some(true)) => Some(true),
                        (Some(false), Some(false)) => Some(false),
                        _ => None,
                    },
                    _ => {
                        let atom = self.atom_of_comparison(e)?;
                        eval_atom(&atom, knowledge)
                    }
                }
            }
            _ => None,
        }
    }
    fn add_atoms(&self, expr: usize, truth: bool, knowledge: &mut Vec<Atom>) {
        let e = self.unparen(expr);
        match self.k(e) {
            "unary_expression" if self.op(e) == Some("!") => {
                let n = self.named(e);
                if n.len() == 1 {
                    self.add_atoms(n[0], !truth, knowledge);
                }
            }
            "binary_expression" => {
                let Some(op) = self.op(e) else { return };
                let Ok((l, r)) = self.binary_parts(e) else {
                    return;
                };
                match op {
                    "&&" if truth => {
                        self.add_atoms(l, true, knowledge);
                        self.add_atoms(r, true, knowledge);
                    }
                    "||" if !truth => {
                        self.add_atoms(l, false, knowledge);
                        self.add_atoms(r, false, knowledge);
                    }
                    "===" | "!==" | "==" | "!=" => {
                        if let Some(atom) = self.atom_of_comparison(e) {
                            let eq_truth = if truth { atom.eq } else { !atom.eq };
                            knowledge.push(Atom {
                                key: atom.key,
                                eq: eq_truth,
                                lit: atom.lit,
                            });
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    fn terminates(&self, i: usize, depth: usize) -> R<bool> {
        if depth > 80 {
            return Err("termination recursion".into());
        }
        Ok(match self.k(i) {
            "return_statement" => true,
            "statement_block" => {
                for st in self.named(i) {
                    if self.terminates(st, depth + 1)? {
                        return Ok(true);
                    }
                }
                false
            }
            "if_statement" => {
                if let (Some(c), Some(a)) = (
                    self.field_kid(i, "consequence"),
                    self.field_kid(i, "alternative"),
                ) {
                    self.terminates(c, depth + 1)? && self.terminates(a, depth + 1)?
                } else {
                    false
                }
            }
            _ => false,
        })
    }
    fn process_preceding(
        &self,
        stmt: usize,
        knowledge: &mut Vec<Atom>,
        guards: &mut Vec<DomGuard>,
        depth: usize,
    ) -> R<bool> {
        if depth > 80 {
            return Err("guard depth".into());
        }
        if self.k(stmt) == "if_statement" {
            let cond = self.field_kid(stmt, "condition").ok_or("if condition")?;
            let cons = self
                .field_kid(stmt, "consequence")
                .ok_or("if consequence")?;
            let alt = self.field_kid(stmt, "alternative");
            if alt.is_none() && self.terminates(cons, depth + 1)? {
                if self.truth_under(cond, knowledge) == Some(true) {
                    return Ok(true);
                }
                guards.push(DomGuard {
                    node: stmt,
                    truth: false,
                });
                self.add_atoms(cond, false, knowledge);
                return Ok(false);
            }
            if alt.is_none() && self.truth_under(cond, knowledge) == Some(true) {
                let mut sub = knowledge.clone();
                self.add_atoms(cond, true, &mut sub);
                self.collect_block_exit_guards(cons, &mut sub, guards, depth + 1)?;
            }
        }
        self.terminates(stmt, depth + 1)
    }
    fn collect_block_exit_guards(
        &self,
        block: usize,
        knowledge: &mut Vec<Atom>,
        guards: &mut Vec<DomGuard>,
        depth: usize,
    ) -> R<()> {
        if depth > 80 {
            return Err("block guard depth".into());
        }
        for st in self.named(block) {
            if self.process_preceding(st, knowledge, guards, depth + 1)? {
                break;
            }
        }
        Ok(())
    }
    fn dominating_guards(&self, reduce_body: usize, target: usize) -> R<Vec<DomGuard>> {
        if !self.is_descendant(target, reduce_body) {
            return Err(format!("target {target} is outside reduce"));
        }
        let mut path = Vec::new();
        let mut cur = Some(target);
        while let Some(x) = cur {
            path.push(x);
            if x == reduce_body {
                break;
            }
            cur = self.parents[x];
        }
        if path.last().copied() != Some(reduce_body) {
            return Err("target ancestry".into());
        }
        path.reverse();
        let mut knowledge: Vec<Atom> = Vec::new();
        // Branch predicates from the target's enclosing path are true facts for
        // every statement on that path, including statements evaluated before
        // the branch test.  Seeding them lets earlier guards be recognised when
        // an operation-local branch (for example op === "add") implies an
        // earlier op category test.
        for w in path.windows(2) {
            let cur = w[0];
            let next = w[1];
            if self.k(cur) == "if_statement" {
                let cond = self.field_kid(cur, "condition").ok_or("if condition")?;
                let cons = self.field_kid(cur, "consequence").ok_or("if consequence")?;
                let alt = self.field_kid(cur, "alternative");
                if next == cons {
                    self.add_atoms(cond, true, &mut knowledge);
                } else if Some(next) == alt {
                    self.add_atoms(cond, false, &mut knowledge);
                }
            }
        }
        let mut guards: Vec<DomGuard> = Vec::new();
        for w in path.windows(2) {
            let cur = w[0];
            let next = w[1];
            match self.k(cur) {
                "statement_block" => {
                    let stmts = self.named(cur);
                    let pos = stmts
                        .iter()
                        .position(|&x| x == next)
                        .ok_or_else(|| format!("non-statement path {next} in {cur}"))?;
                    for &st in &stmts[..pos] {
                        if self.process_preceding(st, &mut knowledge, &mut guards, 0)? {
                            return Err(format!(
                                "target {target} is unreachable after terminating node {st}"
                            ));
                        }
                    }
                }
                "if_statement" => {
                    let cond = self.field_kid(cur, "condition").ok_or("if condition")?;
                    let cons = self.field_kid(cur, "consequence").ok_or("if consequence")?;
                    let alt = self.field_kid(cur, "alternative");
                    if next == cons {
                        guards.push(DomGuard {
                            node: cur,
                            truth: true,
                        });
                    } else if Some(next) == alt {
                        guards.push(DomGuard {
                            node: cur,
                            truth: false,
                        });
                    } else if next != cond {
                        return Err(format!("unexpected if child {next}"));
                    }
                }
                _ => {}
            }
        }
        let mut seen = HashSet::new();
        guards.retain(|g| seen.insert((g.node, g.truth)));
        Ok(guards)
    }
    fn condition_non_undefined(&self, cond: usize, truth: bool, alias_sym: usize) -> Option<bool> {
        let e = self.unparen(cond);
        match self.k(e) {
            "unary_expression" if self.op(e) == Some("!") => {
                let n = self.named(e);
                if n.len() == 1 {
                    return self.condition_non_undefined(n[0], !truth, alias_sym);
                }
                None
            }
            "binary_expression" => {
                let op = self.op(e)?;
                if !matches!(op, "===" | "==" | "!==" | "!=") {
                    return None;
                }
                let (l, r) = self.binary_parts(e).ok()?;
                let l = self.unparen(l);
                let r = self.unparen(r);
                let l_id = self.k(l) == "identifier" && self.sym(l) == Some(alias_sym);
                let r_id = self.k(r) == "identifier" && self.sym(r) == Some(alias_sym);
                let l_un = self.k(l) == "undefined";
                let r_un = self.k(r) == "undefined";
                if !((l_id && r_un) || (r_id && l_un)) {
                    return None;
                }
                Some(match op {
                    "===" | "==" => !truth,
                    "!==" | "!=" => truth,
                    _ => false,
                })
            }
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Lit {
    Str(String),
    Num(i64),
    Undefined,
    Null,
    Bool(bool),
}

impl Lit {
    fn same_variant(&self, other: &Lit) -> bool {
        matches!(
            (self, other),
            (Lit::Str(_), Lit::Str(_))
                | (Lit::Num(_), Lit::Num(_))
                | (Lit::Undefined, Lit::Undefined)
                | (Lit::Null, Lit::Null)
                | (Lit::Bool(_), Lit::Bool(_))
        )
    }
}

#[derive(Clone)]
struct Atom {
    key: String,
    eq: bool,
    lit: Lit,
}

fn eval_atom(atom: &Atom, knowledge: &[Atom]) -> Option<bool> {
    let mut result: Option<bool> = None;
    for k in knowledge {
        if k.key != atom.key {
            continue;
        }
        let b = if k.lit == atom.lit {
            // k.eq && atom.eq: key == lit and key == lit -> true.
            // k.eq && !atom.eq: key == lit and key != lit -> false.
            k.eq == atom.eq
        } else if k.eq && k.lit.same_variant(&atom.lit) {
            !atom.eq
        } else {
            continue;
        };
        match result {
            None => result = Some(b),
            Some(old) if old != b => return None,
            _ => {}
        }
    }
    result
}

#[derive(Clone)]
struct DomGuard {
    node: usize,
    truth: bool,
}

#[derive(Clone)]
struct GuardInfo {
    condition: Option<usize>,
    error_code: Option<String>,
    outcome: String,
}

#[derive(Clone)]
struct FieldConstraint {
    field: String,
    min: Option<i64>,
    max: Option<i64>,
    guard_node: Option<usize>,
    helper: Option<String>,
    helper_fn_id: Option<usize>,
    builtin: Option<String>,
    type_name: Option<String>,
    pattern: Option<String>,
    evidence: Vec<usize>,
}

#[derive(Clone)]
struct VarDecl {
    decl: usize,
    init: usize,
    name_node: usize,
}

struct Env {
    vars: HashMap<usize, VarDecl>,
    writes: HashMap<usize, Vec<usize>>,
}

impl Env {
    fn written(&self, sym: usize) -> bool {
        self.writes.get(&sym).is_some_and(|v| !v.is_empty())
    }
}

#[derive(Clone)]
struct LocalResolution {
    leaf: usize,
    symbols: Vec<usize>,
    chain: Vec<usize>,
}

#[derive(Clone)]
struct CommandOrigin {
    field: String,
    symbols: Vec<usize>,
    chain: Vec<usize>,
}

#[derive(Clone)]
struct MapGetOrigin {
    call_node: usize,
    callee: usize,
    receiver: usize,
    args_node: usize,
    key_arg: usize,
    resolution: LocalResolution,
}

#[derive(Clone)]
struct RawPair {
    pair_node: usize,
    key_node: usize,
    key: String,
    value_node: usize,
}

#[derive(Clone)]
struct RawRowSet {
    call_node: usize,
    args_node: usize,
    key_arg: usize,
    object_node: usize,
    pairs: Vec<RawPair>,
}

#[derive(Clone)]
struct RawDelete {
    call_node: usize,
    args_node: usize,
    key_arg: usize,
}

#[derive(Clone)]
enum FieldMember {
    Seq {
        member_node: usize,
    },
    Row {
        member_node: usize,
        field: String,
        map_get: MapGetOrigin,
        base_sym: Option<usize>,
    },
}

struct RawInc {
    node: usize,
    op_node: Option<usize>,
    left: usize,
    right: usize,
    step: i64,
    field: String,
    member_node: usize,
    base_sym: Option<usize>,
    map_get: Option<MapGetOrigin>,
}

struct SeqValid {
    raw: RawInc,
    cmp_node: usize,
    cmp_op: String,
    other: usize,
    origin: CommandOrigin,
    fc: FieldConstraint,
    dom: Vec<DomGuard>,
    field_guard: DomGuard,
    field_guard_call: usize,
    rule_guard: usize,
    rule_cond: usize,
    rule_op: String,
    rule_error: Option<String>,
}

struct VerValid {
    raw: RawInc,
    var_decl: usize,
    name_node: usize,
    decl_sym: usize,
    alias_sym: usize,
    map_get: MapGetOrigin,
    dom: Vec<DomGuard>,
    non_undefined_guard: DomGuard,
    key: KeyValid,
    used_in_rows: Vec<usize>,
}

struct KeyValid {
    origin: CommandOrigin,
    fc: FieldConstraint,
    dom: Vec<DomGuard>,
    guard: DomGuard,
    guard_call: usize,
}

#[derive(Clone)]
enum PairOrigin {
    CommandSafe {
        origin: CommandOrigin,
        fc: Box<FieldConstraint>,
        guard: DomGuard,
        guard_call: usize,
        dom: Vec<DomGuard>,
    },
    Constant {
        value: i64,
        node: usize,
    },
    Increment {
        cand_idx: usize,
        chain: Vec<usize>,
        symbols: Vec<usize>,
    },
}

struct ClassifiedPair {
    raw: RawPair,
    origin: PairOrigin,
}

struct ClassifiedRow {
    raw: RawRowSet,
    key: KeyValid,
    dom: Vec<DomGuard>,
    pairs: Vec<ClassifiedPair>,
}

struct FieldRange {
    min: i64,
    max: i64,
    conditional_upper: bool,
    basis: String,
    evidence: Vec<usize>,
}

fn resolve_local_leaf(m: &Model, expr: usize, env: &Env) -> R<LocalResolution> {
    let mut chain = Vec::new();
    let mut symbols = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = m.unparen(expr);
    for _ in 0..32 {
        chain.push(cur);
        if m.k(cur) == "identifier" {
            if let Some(s) = m.sym(cur) {
                if let Some(vd) = env.vars.get(&s) {
                    if !seen.insert(s) {
                        return Err("cyclic local binding".into());
                    }
                    symbols.push(s);
                    chain.extend([vd.name_node, vd.decl, vd.init]);
                    cur = m.unparen(vd.init);
                    continue;
                }
            }
        }
        break;
    }
    chain.sort_unstable();
    chain.dedup();
    symbols.sort_unstable();
    symbols.dedup();
    Ok(LocalResolution {
        leaf: cur,
        symbols,
        chain,
    })
}

fn expr_command_field(
    m: &Model,
    expr: usize,
    env: &Env,
    command_sym: usize,
) -> R<Option<CommandOrigin>> {
    let res = resolve_local_leaf(m, expr, env)?;
    let leaf = res.leaf;
    if m.k(leaf) != "member_expression" {
        return Ok(None);
    }
    let (obj, prop) = m.member_parts(leaf)?;
    let obj = m.unparen(obj);
    if m.k(obj) != "identifier" || m.sym(obj) != Some(command_sym) {
        return Ok(None);
    }
    if m.k(prop) != "property_identifier" {
        return Ok(None);
    }
    let Some(field) = m.tok(prop) else {
        return Ok(None);
    };
    let mut chain = res.chain;
    chain.extend([leaf, obj, prop]);
    chain.sort_unstable();
    chain.dedup();
    Ok(Some(CommandOrigin {
        field: field.to_owned(),
        symbols: res.symbols,
        chain,
    }))
}

fn expr_map_get(
    m: &Model,
    expr: usize,
    env: &Env,
    state_sym: usize,
    map_field: &str,
) -> R<Option<MapGetOrigin>> {
    let res = resolve_local_leaf(m, expr, env)?;
    let leaf = res.leaf;
    if m.k(leaf) != "call_expression" {
        return Ok(None);
    }
    let (callee, args) = m.call_parts(leaf)?;
    let callee_u = m.unparen(callee);
    if m.k(callee_u) != "member_expression" {
        return Ok(None);
    }
    let (base, prop) = m.member_parts(callee_u)?;
    if m.tok(prop) != Some("get") || !m.is_state_member(base, state_sym, map_field) {
        return Ok(None);
    }
    let arg_list = m.named(args);
    if arg_list.len() != 1 {
        return Ok(None);
    }
    let mut chain = res.chain.clone();
    chain.extend([leaf, callee_u, args, arg_list[0]]);
    chain.sort_unstable();
    chain.dedup();
    Ok(Some(MapGetOrigin {
        call_node: leaf,
        callee: callee_u,
        receiver: base,
        args_node: args,
        key_arg: arg_list[0],
        resolution: LocalResolution {
            leaf,
            symbols: res.symbols,
            chain,
        },
    }))
}

fn parse_pair_object(m: &Model, obj_expr: usize) -> R<(usize, Vec<RawPair>)> {
    let obj = m.unparen(obj_expr);
    if m.k(obj) != "object" {
        return Err(format!("row literal is not an object: {obj}"));
    }
    let mut pairs = Vec::new();
    let mut seen = BTreeSet::new();
    for p in m.named(obj) {
        if m.k(p) != "pair" {
            return Err(format!("non-pair row object member at {p}"));
        }
        let pn = m.named(p);
        let key_node = m
            .field_kid(p, "key")
            .or_else(|| m.field_kid(p, "property"))
            .or_else(|| pn.first().copied())
            .ok_or_else(|| format!("row pair key missing at {p}"))?;
        let value_node = m
            .field_kid(p, "value")
            .or_else(|| pn.get(1).copied())
            .ok_or_else(|| format!("row pair value missing at {p}"))?;
        if m.k(key_node) != "property_identifier" {
            return Err(format!("computed or shorthand row key at {p}"));
        }
        let key = m
            .tok(key_node)
            .ok_or_else(|| format!("row key token missing at {key_node}"))?
            .to_owned();
        if key == "__proto__" || !seen.insert(key.clone()) {
            return Err(format!("duplicate or unsafe row key {key:?} at {p}"));
        }
        pairs.push(RawPair {
            pair_node: p,
            key_node,
            key,
            value_node,
        });
    }
    if pairs.is_empty() {
        return Err(format!("empty row literal at {obj}"));
    }
    Ok((obj, pairs))
}

fn parse_contract_guards(c: &Value) -> R<HashMap<usize, GuardInfo>> {
    let guards = c["constraints"]["guards"]
        .as_array()
        .ok_or("contract guards")?;
    let mut out = HashMap::new();
    for g in guards {
        let node = g["node_id"].as_u64().ok_or("guard node")? as usize;
        let info = GuardInfo {
            condition: g["condition_node_id"].as_u64().map(|v| v as usize),
            error_code: g["error_code"].as_str().map(|s| s.to_owned()),
            outcome: g["outcome"].as_str().unwrap_or("").to_owned(),
        };
        if out.insert(node, info).is_some() {
            return Err(format!("duplicate contract guard node {node}"));
        }
    }
    Ok(out)
}

fn parse_field_constraints(c: &Value) -> R<HashMap<String, FieldConstraint>> {
    let obj = c["constraints"]["field_constraints"]
        .as_object()
        .ok_or("contract field_constraints")?;
    let mut out = HashMap::new();
    for (key, v) in obj {
        let field = v["field"].as_str().unwrap_or(key).to_owned();
        let min = v["min"].as_i64();
        let max = v["max"].as_i64();
        if let (Some(a), Some(b)) = (min, max) {
            if a > b {
                return Err(format!("field {field} has inverted bounds"));
            }
        }
        let mut evidence = Vec::new();
        if let Some(arr) = v["evidence"].as_array() {
            for x in arr {
                if let Some(n) = x.as_u64() {
                    evidence.push(n as usize);
                }
            }
        }
        let fc = FieldConstraint {
            field,
            min,
            max,
            guard_node: v["guard_node_id"].as_u64().map(|n| n as usize),
            helper: v["helper"].as_str().map(|s| s.to_owned()),
            helper_fn_id: v["helper_function_id"].as_u64().map(|n| n as usize),
            builtin: v["builtin"].as_str().map(|s| s.to_owned()),
            type_name: v["type"].as_str().map(|s| s.to_owned()),
            pattern: v["pattern"].as_str().map(|s| s.to_owned()),
            evidence,
        };
        out.insert(key.clone(), fc);
    }
    Ok(out)
}

fn verify_condition_helper(
    m: &Model,
    cond: usize,
    guard_truth: bool,
    helper_name: Option<&str>,
    builtin: Option<&str>,
    allowed_symbols: &[usize],
) -> R<usize> {
    let mut e = m.unparen(cond);
    let mut truth = guard_truth;
    let mut flips = 0;
    while m.k(e) == "unary_expression" && m.op(e) == Some("!") && flips < 32 {
        let n = m.named(e);
        if n.len() != 1 {
            return Err(format!("malformed negation at {e}"));
        }
        truth = !truth;
        flips += 1;
        e = m.unparen(n[0]);
    }
    if !truth {
        return Err(format!(
            "condition at {cond} does not establish validation predicate"
        ));
    }
    if m.k(e) != "call_expression" {
        return Err(format!("guard condition at {cond} is not a helper call"));
    }
    let (callee, args) = m.call_parts(e)?;
    let callee_u = m.unparen(callee);
    let mut matched = false;
    if m.k(callee_u) == "identifier" {
        if let (Some(t), Some(h)) = (m.tok(callee_u), helper_name) {
            if t == h {
                matched = true;
            }
        }
        if let Some(b) = builtin {
            let parts: Vec<&str> = b.split('.').collect();
            if parts.last().copied() == m.tok(callee_u) && parts.len() == 1 && helper_name.is_none()
            {
                matched = true;
            }
        }
    } else if let Some((None, Some(base), props)) = m.expr_path(callee_u) {
        let path = format!("{base}.{}", props.join("."));
        if builtin == Some(path.as_str()) {
            matched = true;
        }
        if let Some(h) = helper_name {
            if props.last().map(|s| s.as_str()) == Some(h) {
                matched = true;
            }
        }
    }
    if !matched {
        return Err(format!(
            "guard at {e} does not call expected helper {:?}/{:?}",
            helper_name, builtin
        ));
    }
    let arg_list = m.named(args);
    if arg_list.len() != 1 {
        return Err(format!("validation helper arity at {e}"));
    }
    let arg = m.unparen(arg_list[0]);
    let sym = m
        .sym(arg)
        .filter(|s| allowed_symbols.contains(s))
        .ok_or_else(|| format!("validation helper argument at {arg} is not the checked local"))?;
    let _ = sym;
    Ok(e)
}

fn collect_env(m: &Model) -> R<Env> {
    let mut env = Env {
        vars: HashMap::new(),
        writes: HashMap::new(),
    };
    for (i, n) in m.nodes.iter().enumerate() {
        match m.k(i) {
            "variable_declarator" => {
                let nn = m.named(i);
                if nn.len() >= 2 && m.k(nn[0]) == "identifier" {
                    if let Some(s) = m.sym(nn[0]) {
                        if env
                            .vars
                            .insert(
                                s,
                                VarDecl {
                                    decl: i,
                                    init: nn[1],
                                    name_node: nn[0],
                                },
                            )
                            .is_some()
                        {
                            return Err(format!("duplicate local declaration symbol {s}"));
                        }
                    }
                }
            }
            "assignment_expression" | "augmented_assignment_expression" => {
                if let Ok((l, _)) = m.assign_parts(i) {
                    let l = m.unparen(l);
                    if m.k(l) == "identifier" {
                        if let Some(s) = m.sym(l) {
                            env.writes.entry(s).or_default().push(i);
                        }
                    }
                }
            }
            "update_expression" => {
                if let Some(arg) = m.named(i).first().copied() {
                    let arg = m.unparen(arg);
                    if m.k(arg) == "identifier" {
                        if let Some(s) = m.sym(arg) {
                            env.writes.entry(s).or_default().push(i);
                        }
                    }
                }
            }
            _ => {
                let _ = n;
            }
        }
    }
    Ok(env)
}

fn mark_subtree(m: &Model, root: usize) -> Vec<bool> {
    let mut inside = vec![false; m.nodes.len()];
    let mut stack = vec![root];
    while let Some(i) = stack.pop() {
        if inside[i] {
            continue;
        }
        inside[i] = true;
        for &j in &m.kids[i] {
            stack.push(j);
        }
    }
    inside
}

fn find_field_guard(
    m: &Model,
    dom: &[DomGuard],
    fc: &FieldConstraint,
    symbols: &[usize],
) -> R<(DomGuard, usize)> {
    let guard_node = fc
        .guard_node
        .ok_or_else(|| format!("field {} has no validation guard", fc.field))?;
    if m.k(guard_node) != "if_statement" {
        return Err(format!("field guard {guard_node} is not an if statement"));
    }
    let dg = dom
        .iter()
        .find(|g| g.node == guard_node)
        .cloned()
        .ok_or_else(|| {
            format!(
                "field {} guard {guard_node} does not dominate the inferred operation",
                fc.field
            )
        })?;
    let cond = m
        .field_kid(guard_node, "condition")
        .ok_or("guard condition missing")?;
    let call = verify_condition_helper(
        m,
        cond,
        dg.truth,
        fc.helper.as_deref(),
        fc.builtin.as_deref(),
        symbols,
    )?;
    Ok((dg, call))
}

fn safe_fc(fc: &FieldConstraint, safe_min: i64, safe_max: i64) -> R<(i64, i64)> {
    let min = fc
        .min
        .ok_or_else(|| format!("field {} has no lower safe bound", fc.field))?;
    let max = fc
        .max
        .ok_or_else(|| format!("field {} has no upper safe bound", fc.field))?;
    if min > max || min < safe_min || max > safe_max {
        return Err(format!("field {} bounds escape safe range", fc.field));
    }
    Ok((min, max))
}

fn guard_json(m: &Model, guards: &[DomGuard], guard_map: &HashMap<usize, GuardInfo>) -> Vec<Value> {
    guards
        .iter()
        .map(|g| {
            let mut o = json!({
                "guard_node_id": g.node,
                "condition_truth": g.truth,
            });
            if let Some(cond) = m.field_kid(g.node, "condition") {
                o["condition_node_id"] = json!(cond);
            }
            if let Some(info) = guard_map.get(&g.node) {
                o["outcome"] = json!(info.outcome);
                if let Some(ec) = &info.error_code {
                    o["error_code"] = json!(ec);
                }
            }
            o
        })
        .collect()
}

fn unique_ids(ids: &mut Vec<usize>) {
    ids.sort_unstable();
    ids.dedup();
}

pub fn infer(
    graph: &serde_json::Value,
    contract: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let m = Model::parse(graph)?;
    let guard_map = parse_contract_guards(contract)?;
    let field_constraints = parse_field_constraints(contract)?;

    let target = &contract["target"];
    let state_sym = target["state_parameter"]["symbol"]
        .as_u64()
        .or_else(|| target["state_parameter"]["node_id"].as_u64())
        .ok_or("contract state parameter")? as usize;
    let command_sym = target["command_parameter"]["symbol"]
        .as_u64()
        .or_else(|| target["command_parameter"]["node_id"].as_u64())
        .ok_or("contract command parameter")? as usize;
    let reduce_id = target["function_id"].as_u64().ok_or("contract reduce id")? as usize;
    if reduce_id >= m.nodes.len() {
        return Err("contract reduce id out of range".into());
    }
    let (_, params_node, reduce_body) = m.function_parts(reduce_id)?;
    let params = m.param_symbols(params_node)?;
    if params.len() < 2 || params[0] != state_sym || params[1] != command_sym {
        return Err("contract parameters do not match reduce syntax".into());
    }

    let mut functions: HashMap<String, usize> = HashMap::new();
    for &i in &m.named(0) {
        if m.k(i) == "function_declaration" {
            let (name, _, _) = m.function_parts(i)?;
            if let Some(t) = m.tok(name) {
                if functions.insert(t.to_owned(), i).is_some() {
                    return Err(format!("duplicate function {t}"));
                }
            }
        }
    }
    for fc in field_constraints.values() {
        if let Some(hid) = fc.helper_fn_id {
            if hid >= m.nodes.len() || m.k(hid) != "function_declaration" {
                return Err(format!("field {} helper function id invalid", fc.field));
            }
        }
        if let Some(h) = &fc.helper {
            if fc.helper_fn_id.is_some() && !functions.contains_key(h) {
                return Err(format!("field {} helper {h} not found in graph", fc.field));
            }
        }
    }

    let safe = &contract["constraints"]["safe_integer"];
    let safe_min = safe["min"].as_i64().ok_or("safe min")?;
    let safe_max = safe["max"].as_i64().ok_or("safe max")?;
    if safe_min >= safe_max || safe_min > 0 || safe_max < 0 {
        return Err("invalid safe integer range in contract".into());
    }
    let max_text = safe_max.to_string();
    let mut max_nodes: Vec<usize> = m
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n["type"] == "number" && n["attrs"]["token"].as_str() == Some(&max_text))
        .map(|(i, _)| i)
        .collect();
    unique_ids(&mut max_nodes);
    if max_nodes.is_empty() {
        return Err("contract safe max is absent from graph syntax".into());
    }
    let mut min_nodes = Vec::new();
    if safe_min < 0 {
        let min_text = safe_min
            .checked_abs()
            .ok_or("safe min absolute overflow")?
            .to_string();
        min_nodes = m
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| {
                n["type"] == "number" && n["attrs"]["token"].as_str() == Some(&min_text)
            })
            .map(|(i, _)| i)
            .collect();
        unique_ids(&mut min_nodes);
        if min_nodes.is_empty() {
            return Err("contract safe min is absent from graph syntax".into());
        }
    }
    if let Some(helpers) = contract["constraints"]["helpers"].as_array() {
        for h in helpers {
            let is_safe = h["builtin"].as_str() == Some("Number.isSafeInteger")
                || h["name"].as_str() == Some("isSafeInteger");
            if is_safe {
                if h["min"].as_i64() != Some(safe_min) || h["max"].as_i64() != Some(safe_max) {
                    return Err("safe-integer helper range mismatch".into());
                }
                if let Some(fid) = h["function_id"].as_u64() {
                    if fid as usize >= m.nodes.len() || m.k(fid as usize) != "function_declaration"
                    {
                        return Err("safe-integer helper function id invalid".into());
                    }
                }
            }
        }
    }
    for fc in field_constraints.values() {
        let is_safe = fc.builtin.as_deref() == Some("Number.isSafeInteger")
            || fc.helper.as_deref() == Some("isSafeInteger");
        if is_safe && (fc.min != Some(safe_min) || fc.max != Some(safe_max)) {
            return Err(format!(
                "field {} safe bounds disagree with contract",
                fc.field
            ));
        }
    }

    let init_fields = contract["constraints"]["state"]["initial_fields"]
        .as_array()
        .ok_or("contract initial state fields")?;
    let mut map_field: Option<String> = None;
    for f in init_fields {
        if f["value"]["kind"] == "new_expression" && f["value"]["constructor"] == "Map" {
            let field = f["field"].as_str().ok_or("initial Map field")?;
            if map_field.replace(field.to_owned()).is_some() {
                return Err("multiple initial Map fields".into());
            }
        }
    }
    let map_field = map_field.ok_or("no initial Map state field")?;
    let seq_rule = &contract["constraints"]["state"]["sequence_rule"];
    let counter_path = seq_rule["counter_path"]
        .as_str()
        .ok_or("sequence counter path")?;
    let seq_field = counter_path
        .rsplit('.')
        .next()
        .filter(|s| !s.is_empty())
        .ok_or("sequence counter field")?
        .to_owned();
    let rule_field = seq_rule["field"]
        .as_str()
        .ok_or("sequence command field")?
        .to_owned();
    if rule_field != seq_field {
        return Err("command sequence field and state counter differ; uncertain".into());
    }
    let step = seq_rule["step"].as_i64().ok_or("sequence step")?;
    if step != 1 {
        return Err(format!("sequence step {step} is not +1"));
    }
    let rule_guard = seq_rule["guard_node_id"].as_u64().ok_or("sequence guard")? as usize;
    let rule_cond = seq_rule["condition_node_id"]
        .as_u64()
        .ok_or("sequence condition")? as usize;
    let rule_op = seq_rule["operator"]
        .as_str()
        .ok_or("sequence operator")?
        .to_owned();
    let rule_error = seq_rule["error_code"].as_str().map(|s| s.to_owned());

    let key_field = contract["constraints"]["key_pattern"]["field"]
        .as_str()
        .unwrap_or("key")
        .to_owned();
    let key_fc = field_constraints
        .get(&key_field)
        .cloned()
        .ok_or_else(|| format!("no contract constraint for key field {key_field}"))?;

    let env = collect_env(&m)?;
    let in_reduce = mark_subtree(&m, reduce_body);

    // Discover map.set / map.delete operations inside reduce.
    let mut raw_rows: Vec<RawRowSet> = Vec::new();
    let mut raw_deletes: Vec<RawDelete> = Vec::new();
    for (i, &inside) in in_reduce.iter().enumerate() {
        if !inside || m.k(i) != "call_expression" {
            continue;
        }
        let (callee, args) = m.call_parts(i)?;
        let callee_u = m.unparen(callee);
        if m.k(callee_u) != "member_expression" {
            continue;
        }
        let (base, prop) = m.member_parts(callee_u)?;
        let method = m.tok(prop).unwrap_or("");
        if !m.is_state_member(base, state_sym, &map_field) {
            continue;
        }
        match method {
            "set" => {
                let args_n = m.named(args);
                if args_n.len() != 2 {
                    return Err(format!("map.set arity at {i}"));
                }
                let (obj, pairs) = parse_pair_object(&m, args_n[1])?;
                raw_rows.push(RawRowSet {
                    call_node: i,
                    args_node: args,
                    key_arg: args_n[0],
                    object_node: obj,
                    pairs,
                });
            }
            "delete" => {
                let args_n = m.named(args);
                if args_n.len() != 1 {
                    return Err(format!("map.delete arity at {i}"));
                }
                raw_deletes.push(RawDelete {
                    call_node: i,
                    args_node: args,
                    key_arg: args_n[0],
                });
            }
            "get" | "has" | "forEach" => {}
            _ => {
                return Err(format!(
                    "unsupported or mutating state map method {method:?} at {i}"
                ))
            }
        }
    }
    if raw_rows.is_empty() {
        return Err("no state map.set row literals found".into());
    }
    let mut shape_keys: Option<BTreeSet<String>> = None;
    for rs in &raw_rows {
        let keys: BTreeSet<String> = rs.pairs.iter().map(|p| p.key.clone()).collect();
        if let Some(first) = &shape_keys {
            if *first != keys {
                return Err(format!(
                    "unstable row record shape at object {}",
                    rs.object_node
                ));
            }
        } else {
            shape_keys = Some(keys);
        }
    }
    let shape_set = shape_keys.ok_or("row shape missing")?;

    let classify_member = |expr: usize| -> R<Option<FieldMember>> {
        let e = m.unparen(expr);
        if m.k(e) != "member_expression" {
            return Ok(None);
        }
        let (base, prop) = m.member_parts(e)?;
        let field = m.tok(prop).ok_or("member field token")?.to_owned();
        let base_u = m.unparen(base);
        if m.k(base_u) == "identifier" && m.sym(base_u) == Some(state_sym) && field == seq_field {
            return Ok(Some(FieldMember::Seq { member_node: e }));
        }
        if shape_set.contains(&field) {
            if let Some(mg) = expr_map_get(&m, base, &env, state_sym, &map_field)? {
                let base_sym = if m.k(base_u) == "identifier" {
                    m.sym(base_u)
                } else {
                    None
                };
                return Ok(Some(FieldMember::Row {
                    member_node: e,
                    field,
                    map_get: mg,
                    base_sym,
                }));
            }
            // A shaped field accessed on a non-row-lookup value is uncertain.
            return Err(format!(
                "field {field:?} accessed without a proven state.rows.get at {e}"
            ));
        }
        Ok(None)
    };

    let mut raw_seq: Vec<RawInc> = Vec::new();
    let mut raw_ver: Vec<RawInc> = Vec::new();
    for (i, &inside) in in_reduce.iter().enumerate() {
        if !inside || m.k(i) != "binary_expression" {
            continue;
        }
        let op = m.op(i).unwrap_or("");
        let (l, r) = m.binary_parts(i)?;
        let lm = classify_member(l)?;
        let rm = classify_member(r)?;
        if lm.is_none() && rm.is_none() {
            continue;
        }
        let arithmetic = matches!(
            op,
            "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^" | "<<" | ">>" | ">>>"
        );
        if !arithmetic {
            continue;
        }
        if op != "+" || rm.is_some() || lm.is_none() {
            return Err(format!(
                "unsupported or uncertain arithmetic mutation on record/sequence field at {i}"
            ));
        }
        let step_val = m.int_lit(r).ok_or_else(|| {
            format!("non-literal increment/arithmetic on record/sequence field at {i}")
        })?;
        match lm.unwrap() {
            FieldMember::Seq { member_node } => {
                if step_val != 1 {
                    return Err(format!(
                        "sequence mutation step {step_val} is not +1 at {i}"
                    ));
                }
                raw_seq.push(RawInc {
                    node: i,
                    op_node: m.op_node(i),
                    left: l,
                    right: r,
                    step: step_val,
                    field: seq_field.clone(),
                    member_node,
                    base_sym: None,
                    map_get: None,
                });
            }
            FieldMember::Row {
                member_node,
                field,
                map_get,
                base_sym,
            } => {
                if step_val != 1 {
                    return Err(format!(
                        "row field {field} mutation step {step_val} is not +1 at {i}"
                    ));
                }
                raw_ver.push(RawInc {
                    node: i,
                    op_node: m.op_node(i),
                    left: l,
                    right: r,
                    step: step_val,
                    field,
                    member_node,
                    base_sym,
                    map_get: Some(map_get),
                });
            }
        }
    }

    if raw_seq.len() != 1 {
        return Err(format!(
            "expected one guarded sequence +1, found {}",
            raw_seq.len()
        ));
    }
    if raw_ver.is_empty() {
        return Err("no guarded row-field +1 increments found".into());
    }

    // Validate sequence increment.
    let seq_raw = raw_seq.pop().unwrap();
    if seq_raw.node >= m.nodes.len() {
        return Err("sequence increment out of range".into());
    }
    let mut p = m.parents[seq_raw.node];
    while let Some(x) = p {
        if m.k(x) == "parenthesized_expression" {
            p = m.parents[x];
        } else {
            break;
        }
    }
    let cmp_node = p.ok_or("sequence increment lacks comparison parent")?;
    if m.k(cmp_node) != "binary_expression" {
        return Err("sequence increment is not inside a comparison".into());
    }
    let cmp_op = m.op(cmp_node).unwrap_or("").to_owned();
    if !matches!(cmp_op.as_str(), "!==" | "!=") || cmp_op != rule_op {
        return Err(format!(
            "unexpected sequence comparison operator {cmp_op:?}"
        ));
    }
    let (cl, cr) = m.binary_parts(cmp_node)?;
    let other = if m.is_descendant(seq_raw.node, cl) {
        cr
    } else if m.is_descendant(seq_raw.node, cr) {
        cl
    } else {
        return Err("comparison does not contain sequence increment".into());
    };
    let seq_origin = expr_command_field(&m, other, &env, command_sym)?
        .ok_or("sequence comparison other side is not a command field")?;
    if seq_origin.field != rule_field {
        return Err("sequence comparison checks a different field".into());
    }
    for &s in &seq_origin.symbols {
        if env.written(s) {
            return Err(format!("validated sequence local symbol {s} is mutated"));
        }
    }
    let seq_fc = field_constraints
        .get(&rule_field)
        .cloned()
        .ok_or("missing sequence field constraint")?;
    let _ = safe_fc(&seq_fc, safe_min, safe_max)?;
    let seq_dom = m.dominating_guards(reduce_body, seq_raw.node)?;
    let (seq_field_guard, seq_field_guard_call) =
        find_field_guard(&m, &seq_dom, &seq_fc, &seq_origin.symbols)?;
    if rule_guard >= m.nodes.len() || m.k(rule_guard) != "if_statement" {
        return Err("sequence rule guard invalid".into());
    }
    let rule_cond_root = m
        .field_kid(rule_guard, "condition")
        .ok_or("sequence rule guard condition")?;
    if rule_cond_root != rule_cond || !m.is_descendant(seq_raw.node, rule_cond_root) {
        return Err("sequence increment is outside guarded sequence test".into());
    }
    if !m.is_descendant(cmp_node, rule_cond_root) {
        return Err("sequence comparison is outside guarded condition".into());
    }
    let rule_cons = m
        .field_kid(rule_guard, "consequence")
        .ok_or("sequence guard consequence")?;
    if !m.terminates(rule_cons, 0)? {
        return Err("sequence guard does not terminate on mismatch".into());
    }
    let rule_gi = guard_map
        .get(&rule_guard)
        .ok_or("sequence guard missing from contract guards")?;
    if rule_gi.error_code.is_none() || rule_gi.error_code != rule_error {
        return Err("sequence guard error mismatch".into());
    }
    let seq_valid = SeqValid {
        raw: seq_raw,
        cmp_node,
        cmp_op,
        other,
        origin: seq_origin,
        fc: seq_fc,
        dom: seq_dom,
        field_guard: seq_field_guard,
        field_guard_call: seq_field_guard_call,
        rule_guard,
        rule_cond,
        rule_op,
        rule_error,
    };

    // Validate key helper for an expression in the context of dominating guards.
    let validate_key = |key_expr: usize, dom: &[DomGuard]| -> R<KeyValid> {
        let origin = expr_command_field(&m, key_expr, &env, command_sym)?
            .ok_or_else(|| format!("key expression at {key_expr} is not a command field"))?;
        if origin.field != key_field {
            return Err(format!(
                "key expression reads {:?} instead of {:?}",
                origin.field, key_field
            ));
        }
        for &s in &origin.symbols {
            if env.written(s) {
                return Err(format!("validated key local symbol {s} is mutated"));
            }
        }
        let (guard, call) = find_field_guard(&m, dom, &key_fc, &origin.symbols)?;
        Ok(KeyValid {
            origin,
            fc: key_fc.clone(),
            dom: dom.to_vec(),
            guard,
            guard_call: call,
        })
    };

    // Validate version increments and link them to their guarded row lookup.
    let mut ver_valid: Vec<VerValid> = Vec::new();
    for raw in raw_ver {
        let map_get = raw
            .map_get
            .clone()
            .ok_or_else(|| format!("version increment {} lacks row lookup", raw.node))?;
        let mut p = m.parents[raw.node];
        while let Some(x) = p {
            if m.k(x) == "parenthesized_expression" {
                p = m.parents[x];
            } else {
                break;
            }
        }
        let var_decl = p
            .filter(|&x| m.k(x) == "variable_declarator")
            .ok_or_else(|| format!("version increment {} is not a local initializer", raw.node))?;
        let vn = m.named(var_decl);
        if vn.len() < 2 || m.unparen(vn[1]) != raw.node {
            return Err(format!(
                "version increment {} has unexpected initializer shape",
                raw.node
            ));
        }
        let name_node = vn[0];
        if m.k(name_node) != "identifier" {
            return Err("version increment local name is not an identifier".into());
        }
        let decl_sym = m
            .sym(name_node)
            .ok_or("version local lacks lexical symbol")?;
        let vd = env
            .vars
            .get(&decl_sym)
            .ok_or_else(|| format!("version local symbol {decl_sym} not declared"))?;
        if vd.decl != var_decl || vd.init != vn[1] {
            return Err("version local declaration mismatch".into());
        }
        if env.written(decl_sym) {
            return Err(format!("version local symbol {decl_sym} is mutated"));
        }
        for &s in &map_get.resolution.symbols {
            if env.written(s) {
                return Err(format!("row lookup local symbol {s} is mutated"));
            }
        }
        let dom = m.dominating_guards(reduce_body, raw.node)?;
        let alias_sym = raw
            .base_sym
            .ok_or_else(|| format!("version increment {} has no row alias local", raw.node))?;
        if env.written(alias_sym) {
            return Err(format!("row alias local symbol {alias_sym} is mutated"));
        }
        if !env.vars.contains_key(&alias_sym) {
            return Err(format!("row alias symbol {alias_sym} is not a local"));
        }
        let mut non_undefined_guard: Option<DomGuard> = None;
        for g in &dom {
            if m.k(g.node) != "if_statement" {
                continue;
            }
            let cond = m
                .field_kid(g.node, "condition")
                .ok_or("guard condition missing")?;
            if m.condition_non_undefined(cond, g.truth, alias_sym) == Some(true) {
                let cons = m
                    .field_kid(g.node, "consequence")
                    .ok_or("guard consequence missing")?;
                if !m.terminates(cons, 0)? {
                    continue;
                }
                let info = guard_map.get(&g.node).ok_or("guard not in contract")?;
                if info.error_code.is_none() {
                    continue;
                }
                non_undefined_guard = Some(g.clone());
                break;
            }
        }
        let non_undefined_guard = non_undefined_guard.ok_or_else(|| {
            format!(
                "version increment {} is not guarded by a non-undefined check on its row alias",
                raw.node
            )
        })?;
        // Validate key of the state.rows.get call as well.
        let key = validate_key(map_get.key_arg, &dom)?;
        ver_valid.push(VerValid {
            raw,
            var_decl,
            name_node,
            decl_sym,
            alias_sym,
            map_get,
            dom,
            non_undefined_guard,
            key,
            used_in_rows: Vec::new(),
        });
    }
    if ver_valid.is_empty() {
        return Err("version increment validation produced nothing".into());
    }

    // Classify every row literal pair, verifying its guard and safe range.
    let mut rows: Vec<ClassifiedRow> = Vec::new();
    for mut rs in raw_rows {
        let dom = m.dominating_guards(reduce_body, rs.call_node)?;
        let key = validate_key(rs.key_arg, &dom)?;
        let rs_object = rs.object_node;
        let rs_pairs = std::mem::take(&mut rs.pairs);
        let mut pairs = Vec::new();
        for rp in rs_pairs {
            let value_u = m.unparen(rp.value_node);
            let origin = if let Some(v) = m.int_lit(value_u) {
                if v < safe_min || v > safe_max {
                    return Err(format!("row constant {v} escapes safe integer range"));
                }
                PairOrigin::Constant {
                    value: v,
                    node: value_u,
                }
            } else if let Some(origin) = expr_command_field(&m, rp.value_node, &env, command_sym)? {
                let fc = field_constraints
                    .get(&origin.field)
                    .cloned()
                    .ok_or_else(|| {
                        format!("no constraint for row field source {}", origin.field)
                    })?;
                let _ = safe_fc(&fc, safe_min, safe_max)?;
                for &s in &origin.symbols {
                    if env.written(s) {
                        return Err(format!("row field source symbol {s} is mutated"));
                    }
                }
                let (guard, call) = find_field_guard(&m, &dom, &fc, &origin.symbols)?;
                PairOrigin::CommandSafe {
                    origin,
                    fc: Box::new(fc),
                    guard,
                    guard_call: call,
                    dom: dom.clone(),
                }
            } else {
                let res = resolve_local_leaf(&m, rp.value_node, &env)?;
                let leaf = res.leaf;
                let cand_idx = if m.k(leaf) == "binary_expression" {
                    ver_valid.iter().position(|v| v.raw.node == leaf)
                } else {
                    None
                };
                let cand_idx = cand_idx.ok_or_else(|| {
                    format!(
                        "row field {:?} at {} has unknown or unguarded origin",
                        rp.key, rp.pair_node
                    )
                })?;
                if ver_valid[cand_idx].raw.field != rp.key {
                    return Err(format!(
                        "row field {:?} does not match increment field {:?}",
                        rp.key, ver_valid[cand_idx].raw.field
                    ));
                }
                for &s in &res.symbols {
                    if env.written(s) {
                        return Err(format!("row field expression symbol {s} is mutated"));
                    }
                }
                ver_valid[cand_idx].used_in_rows.push(rs_object);
                PairOrigin::Increment {
                    cand_idx,
                    chain: res.chain,
                    symbols: res.symbols,
                }
            };
            pairs.push(ClassifiedPair { raw: rp, origin });
        }
        rows.push(ClassifiedRow {
            raw: rs,
            key,
            dom,
            pairs,
        });
    }
    for v in &mut ver_valid {
        v.used_in_rows.sort_unstable();
        v.used_in_rows.dedup();
        if v.used_in_rows.is_empty() {
            return Err(format!(
                "guarded version increment {} is not written to a stable row field",
                v.raw.node
            ));
        }
    }

    // Every version increment field must have a base constant write and remain
    // within safe bounds conditional on reachable valid state.
    let mut field_ranges: BTreeMap<String, FieldRange> = BTreeMap::new();
    for field in &shape_set {
        let mut constants = Vec::new();
        let mut command_fields = BTreeSet::new();
        let mut command_evidence = Vec::new();
        let mut increment_ev = Vec::new();
        let mut increment_seen = false;
        let mut origin_count = 0usize;
        for row in &rows {
            for p in &row.pairs {
                if &p.raw.key != field {
                    continue;
                }
                origin_count += 1;
                match &p.origin {
                    PairOrigin::Constant { value, node } => {
                        if *value < safe_min || *value > safe_max {
                            return Err("row constant outside safe range".into());
                        }
                        constants.push(*value);
                        command_evidence.push(*node);
                    }
                    PairOrigin::CommandSafe {
                        origin,
                        fc,
                        guard,
                        guard_call,
                        ..
                    } => {
                        command_fields.insert(origin.field.clone());
                        let _ = safe_fc(fc, safe_min, safe_max)?;
                        command_evidence.extend(origin.chain.iter().copied());
                        command_evidence.extend(origin.symbols.iter().copied());
                        command_evidence.push(guard.node);
                        command_evidence.push(*guard_call);
                        command_evidence.push(p.raw.pair_node);
                    }
                    PairOrigin::Increment {
                        cand_idx, chain, ..
                    } => {
                        increment_seen = true;
                        let v = &ver_valid[*cand_idx];
                        if v.raw.field != *field || v.raw.step != 1 {
                            return Err("increment field/step mismatch".into());
                        }
                        command_evidence.extend(chain.iter().copied());
                        increment_ev.push(v.raw.node);
                        increment_ev.extend(v.dom.iter().map(|g| g.node));
                        increment_ev.push(v.non_undefined_guard.node);
                        increment_ev.extend(v.used_in_rows.iter().copied());
                    }
                }
            }
        }
        if origin_count == 0 {
            return Err(format!("row shape field {field} was never written"));
        }
        let range = if increment_seen {
            if !command_fields.is_empty() {
                return Err(format!(
                    "row field {field} mixes command-source and increment origins"
                ));
            }
            if constants.is_empty() {
                return Err(format!(
                    "row field {field} has an increment without a base constant"
                ));
            }
            let min = *constants.iter().min().unwrap();
            if min < safe_min || min >= safe_max {
                return Err(format!("row field {field} increment base unsafe"));
            }
            command_evidence.extend(increment_ev);
            FieldRange {
                min,
                max: safe_max,
                conditional_upper: true,
                basis: "base constant plus guarded +1; upper bound conditional on reachable valid state (no unguarded mutation and reachable seq <= safe max)".into(),
                evidence: command_evidence,
            }
        } else if !command_fields.is_empty() {
            if !constants.is_empty() {
                return Err(format!(
                    "row field {field} mixes constant and command-source origins"
                ));
            }
            if command_fields.len() != 1 {
                return Err(format!("row field {field} mixes multiple command sources"));
            }
            let cf = command_fields.iter().next().unwrap();
            let fc = field_constraints
                .get(cf)
                .ok_or_else(|| format!("missing field constraint {cf}"))?;
            let (min, max) = safe_fc(fc, safe_min, safe_max)?;
            FieldRange {
                min,
                max,
                conditional_upper: false,
                basis: format!("validated command field {cf} at guard"),
                evidence: command_evidence,
            }
        } else {
            let min = *constants.iter().min().unwrap();
            let max = *constants.iter().max().unwrap();
            FieldRange {
                min,
                max,
                conditional_upper: false,
                basis: "literal constant".into(),
                evidence: command_evidence,
            }
        };
        let mut ev = range.evidence.clone();
        unique_ids(&mut ev);
        field_ranges.insert(
            field.clone(),
            FieldRange {
                evidence: ev,
                ..range
            },
        );
    }

    // Protected lexical symbols: validated command locals, row lookups, row
    // field origins, and increment results/aliases.
    let mut protected: BTreeSet<usize> = BTreeSet::new();
    protected.insert(state_sym);
    protected.insert(command_sym);
    for (sym, vd) in &env.vars {
        if let Ok(Some(origin)) = expr_command_field(&m, vd.name_node, &env, command_sym) {
            protected.insert(*sym);
            protected.extend(origin.symbols);
        }
        if let Ok(Some(mg)) = expr_map_get(&m, vd.name_node, &env, state_sym, &map_field) {
            protected.insert(*sym);
            protected.extend(mg.resolution.symbols);
        }
    }
    protected.extend(seq_valid.origin.symbols.iter().copied());
    for v in &ver_valid {
        protected.insert(v.decl_sym);
        protected.insert(v.alias_sym);
        protected.extend(v.map_get.resolution.symbols.iter().copied());
        protected.extend(v.key.origin.symbols.iter().copied());
    }
    for row in &rows {
        protected.extend(row.key.origin.symbols.iter().copied());
        for p in &row.pairs {
            match &p.origin {
                PairOrigin::CommandSafe { origin, .. } => {
                    protected.extend(origin.symbols.iter().copied());
                }
                PairOrigin::Increment { symbols, .. } => {
                    protected.extend(symbols.iter().copied());
                }
                PairOrigin::Constant { .. } => {}
            }
        }
    }

    let is_module_exports = |i: usize| -> bool {
        if m.k(i) != "assignment_expression" {
            return false;
        }
        let Ok((l, _)) = m.assign_parts(i) else {
            return false;
        };
        let l = m.unparen(l);
        if m.k(l) != "member_expression" {
            return false;
        }
        let Ok((base, prop)) = m.member_parts(l) else {
            return false;
        };
        let base = m.unparen(base);
        if m.k(base) != "identifier"
            || m.sym(base).is_some()
            || m.tok(base) != Some("module")
            || m.tok(prop) != Some("exports")
        {
            return false;
        }
        let mut p = m.parents[i];
        let mut steps = 0;
        while let Some(x) = p {
            if matches!(
                m.k(x),
                "function_declaration" | "function_expression" | "arrow_function"
            ) {
                return false;
            }
            p = m.parents[x];
            steps += 1;
            if steps > m.nodes.len() {
                return false;
            }
        }
        true
    };

    let allowed_set: HashSet<usize> = rows.iter().map(|r| r.raw.call_node).collect();
    let mut allowed_delete: HashSet<usize> = HashSet::new();
    let mut delete_evidence = Vec::new();
    for d in raw_deletes {
        let dom = m.dominating_guards(reduce_body, d.call_node)?;
        let key = validate_key(d.key_arg, &dom)?;
        allowed_delete.insert(d.call_node);
        delete_evidence.push(json!({
            "node_id": d.call_node,
            "kind": "state_map_delete",
            "key": {
                "node_id": d.key_arg,
                "command_field": key.origin.field,
                "symbols": key.origin.symbols,
                "guard_node_id": key.guard.node,
                "helper_call_node_id": key.guard_call,
                "evidence": key.origin.chain,
            },
            "guards": guard_json(&m, &dom, &guard_map),
            "conditional": true,
        }));
    }

    // Validate every mutation in the graph; reject unrecognised ones.
    let mut accepted_mutations = Vec::new();
    let mut seq_assign_nodes = Vec::new();
    let seq_assign_evidence = |i: usize| -> R<Value> {
        let (l, r) = m.assign_parts(i)?;
        let l = m.unparen(l);
        if m.k(l) != "member_expression" {
            return Err("state.seq assignment left is not member".into());
        }
        let (base, prop) = m.member_parts(l)?;
        let base_u = m.unparen(base);
        if m.k(base_u) != "identifier"
            || m.sym(base_u) != Some(state_sym)
            || m.tok(prop) != Some(seq_field.as_str())
        {
            return Err("unexpected state seq assignment".into());
        }
        let origin = expr_command_field(&m, r, &env, command_sym)?
            .ok_or("state.seq assigned from non-command field")?;
        if origin.field != seq_field {
            return Err("state.seq assigned from wrong command field".into());
        }
        for &s in &origin.symbols {
            if env.written(s) {
                return Err(format!("assigned sequence local {s} is mutated"));
            }
        }
        let dom = m.dominating_guards(reduce_body, i)?;
        let (field_guard, call) = find_field_guard(&m, &dom, &seq_valid.fc, &origin.symbols)?;
        let rule_ok = dom
            .iter()
            .any(|g| g.node == seq_valid.rule_guard && !g.truth);
        if !rule_ok {
            return Err(format!(
                "state.seq assignment {i} is not dominated by sequence guard {}",
                seq_valid.rule_guard
            ));
        }
        let mut ev = origin.chain.clone();
        ev.extend(origin.symbols.iter().copied());
        ev.push(l);
        ev.push(field_guard.node);
        ev.push(call);
        ev.push(seq_valid.rule_guard);
        unique_ids(&mut ev);
        Ok(json!({
            "node_id": i,
            "kind": "state_seq_assign",
            "left_node_id": l,
            "right_node_id": m.unparen(r),
            "command_field": origin.field,
            "symbols": origin.symbols,
            "sequence_guard_node_id": seq_valid.rule_guard,
            "sequence_guard_condition_node_id": seq_valid.rule_cond,
            "field_guard_node_id": field_guard.node,
            "field_guard_call_node_id": call,
            "guards": guard_json(&m, &dom, &guard_map),
            "evidence": ev,
            "conditional": true,
        }))
    };

    for (i, &inside) in in_reduce.iter().enumerate() {
        match m.k(i) {
            "assignment_expression" => {
                if is_module_exports(i) {
                    continue;
                }
                let (l, r) = m.assign_parts(i)?;
                let l = m.unparen(l);
                match m.k(l) {
                    "identifier" => {
                        let sym = m
                            .sym(l)
                            .ok_or_else(|| format!("assignment to global at {i}"))?;
                        if inside {
                            return Err(format!("rejected local mutation at {i}"));
                        }
                        if sym == state_sym
                            || sym == command_sym
                            || protected.contains(&sym)
                            || !env.vars.contains_key(&sym)
                        {
                            return Err(format!(
                                "rejected or unknown mutation of symbol {sym} at {i}"
                            ));
                        }
                        if env.written(sym) {
                            accepted_mutations.push(json!({
                                "node_id": i,
                                "kind": "local_assign",
                                "symbol": sym,
                                "right_node_id": m.unparen(r),
                                "conditional": true,
                            }));
                        }
                    }
                    "member_expression" => {
                        let (base, prop) = m.member_parts(l)?;
                        let base_u = m.unparen(base);
                        let prop_tok = m.tok(prop).unwrap_or("");
                        let is_state_seq = inside
                            && m.k(base_u) == "identifier"
                            && m.sym(base_u) == Some(state_sym)
                            && prop_tok == seq_field;
                        if !is_state_seq {
                            return Err(format!(
                                "rejected state/record/member mutation at {i} (property {prop_tok:?})"
                            ));
                        }
                        let ev = seq_assign_evidence(i)?;
                        seq_assign_nodes.push(i);
                        accepted_mutations.push(ev);
                    }
                    "subscript_expression" => {
                        return Err(format!("rejected subscript mutation at {i}"));
                    }
                    _ => return Err(format!("rejected assignment target at {i}")),
                }
            }
            "augmented_assignment_expression" => {
                let (l, _) = m.assign_parts(i)?;
                let l = m.unparen(l);
                match m.k(l) {
                    "identifier" => {
                        let sym = m
                            .sym(l)
                            .ok_or_else(|| format!("augmented assignment to global at {i}"))?;
                        if inside
                            || sym == state_sym
                            || sym == command_sym
                            || protected.contains(&sym)
                            || !env.vars.contains_key(&sym)
                        {
                            return Err(format!(
                                "rejected augmented mutation of symbol {sym} at {i}"
                            ));
                        }
                        accepted_mutations.push(json!({
                            "node_id": i,
                            "kind": "local_augmented_assign",
                            "symbol": sym,
                            "conditional": true,
                        }));
                    }
                    _ => return Err(format!("rejected mutated member/subscript at {i}")),
                }
            }
            "update_expression" => {
                let arg = m
                    .named(i)
                    .first()
                    .copied()
                    .ok_or_else(|| format!("update expression without argument at {i}"))?;
                let arg = m.unparen(arg);
                if m.k(arg) != "identifier" {
                    return Err(format!("rejected member/subscript update at {i}"));
                }
                let sym = m
                    .sym(arg)
                    .ok_or_else(|| format!("update of global at {i}"))?;
                if sym == state_sym
                    || sym == command_sym
                    || protected.contains(&sym)
                    || !env.vars.contains_key(&sym)
                {
                    return Err(format!("rejected mutation of symbol {sym} at {i}"));
                }
                accepted_mutations.push(json!({
                    "node_id": i,
                    "kind": "local_update",
                    "symbol": sym,
                    "conditional": true,
                }));
            }
            "call_expression" => {
                let (callee, _) = m.call_parts(i)?;
                let callee_u = m.unparen(callee);
                if m.k(callee_u) != "member_expression" {
                    continue;
                }
                let (base, prop) = m.member_parts(callee_u)?;
                let method = m.tok(prop).unwrap_or("");
                let base_u = m.unparen(base);
                let on_state = m.k(base_u) == "identifier" && m.sym(base_u) == Some(state_sym);
                let on_map = m.is_state_member(base, state_sym, &map_field);
                let on_state_member = m.k(base_u) == "member_expression"
                    && m.k(m.member_parts(base_u)?.0) == "identifier"
                    && m.sym(m.member_parts(base_u)?.0) == Some(state_sym);
                if matches!(method, "set" | "delete" | "clear") {
                    if !(allowed_set.contains(&i) || allowed_delete.contains(&i)) {
                        return Err(format!(
                            "rejected unrecognized map mutation {method:?} at {i}"
                        ));
                    }
                    continue;
                }
                if (on_state || on_map || on_state_member)
                    && !matches!(method, "get" | "has" | "forEach" | "set" | "delete")
                {
                    return Err(format!("unsupported method {method:?} on state at {i}"));
                }
                if matches!(
                    method,
                    "push"
                        | "sort"
                        | "pop"
                        | "shift"
                        | "unshift"
                        | "splice"
                        | "reverse"
                        | "fill"
                        | "copyWithin"
                ) {
                    let mut stack = vec![base];
                    let mut touches_protected = false;
                    while let Some(x) = stack.pop() {
                        if m.k(x) == "identifier" {
                            if let Some(s) = m.sym(x) {
                                if s == state_sym || s == command_sym || protected.contains(&s) {
                                    touches_protected = true;
                                }
                            }
                        }
                        for &j in &m.kids[x] {
                            stack.push(j);
                        }
                    }
                    if touches_protected {
                        return Err(format!(
                            "rejected mutating method {method:?} on protected/state value at {i}"
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    for n in &rows {
        accepted_mutations.push(json!({
            "node_id": n.raw.call_node,
            "kind": "state_map_set",
            "object_node_id": n.raw.object_node,
            "key": {
                "node_id": n.raw.key_arg,
                "command_field": n.key.origin.field,
                "symbols": n.key.origin.symbols,
                "guard_node_id": n.key.guard.node,
                "helper_call_node_id": n.key.guard_call,
                "evidence": n.key.origin.chain,
            },
            "guards": guard_json(&m, &n.dom, &guard_map),
            "conditional": true,
        }));
    }
    accepted_mutations.extend(delete_evidence);

    // Build row/increment evidence and result.
    let mut row_evidence = Vec::new();
    let mut row_ids = Vec::new();
    for row in &rows {
        row_ids.push(row.raw.object_node);
        let mut pair_json = Vec::new();
        for p in &row.pairs {
            let origin = match &p.origin {
                PairOrigin::Constant { value, node } => json!({
                    "kind": "constant",
                    "value": value,
                    "value_node_id": node,
                    "safe_range": {"min": safe_min, "max": safe_max},
                    "conditional": true,
                }),
                PairOrigin::CommandSafe {
                    origin,
                    fc,
                    guard,
                    guard_call,
                    dom,
                } => json!({
                    "kind": "validated_command_field",
                    "command_field": origin.field,
                    "symbols": origin.symbols,
                    "expression_chain_node_ids": origin.chain,
                    "min": fc.min,
                    "max": fc.max,
                    "helper": fc.helper,
                    "builtin": fc.builtin,
                    "guard_node_id": guard.node,
                    "helper_call_node_id": guard_call,
                    "guards": guard_json(&m, dom, &guard_map),
                    "conditional": true,
                }),
                PairOrigin::Increment {
                    cand_idx,
                    chain,
                    symbols,
                } => {
                    let v = &ver_valid[*cand_idx];
                    json!({
                        "kind": "guarded_increment",
                        "increment_node_id": v.raw.node,
                        "increment_step": v.raw.step,
                        "increment_field": v.raw.field,
                        "local_symbol": v.decl_sym,
                        "expression_chain_node_ids": chain,
                        "symbols": symbols,
                        "row_lookup_call_node_id": v.map_get.call_node,
                        "row_lookup_key_node_id": v.map_get.key_arg,
                        "alias_symbol": v.alias_sym,
                        "non_undefined_guard_node_id": v.non_undefined_guard.node,
                        "non_undefined_guard_condition_truth": v.non_undefined_guard.truth,
                        "guards": guard_json(&m, &v.dom, &guard_map),
                        "used_in_row_object_ids": v.used_in_rows,
                        "conditional": true,
                    })
                }
            };
            pair_json.push(json!({
                "pair_node_id": p.raw.pair_node,
                "key_node_id": p.raw.key_node,
                "key": p.raw.key,
                "value_node_id": m.unparen(p.raw.value_node),
                "origin": origin,
            }));
        }
        row_evidence.push(json!({
            "object_node_id": row.raw.object_node,
            "set_call_node_id": row.raw.call_node,
            "arguments_node_id": row.raw.args_node,
            "key_node_id": row.raw.key_arg,
            "key_command_field": row.key.origin.field,
            "key_symbols": row.key.origin.symbols,
            "key_guard_node_id": row.key.guard.node,
            "key_helper_call_node_id": row.key.guard_call,
            "key_evidence": row.key.origin.chain,
            "pairs": pair_json,
            "guards": guard_json(&m, &row.dom, &guard_map),
            "conditional": true,
        }));
    }
    row_ids.sort_unstable();
    row_ids.dedup();

    let mut increments_ids = Vec::new();
    let mut increment_evidence = Vec::new();
    {
        let v = &seq_valid;
        increments_ids.push(v.raw.node);
        let mut ev_ids = vec![
            v.raw.node,
            v.cmp_node,
            v.other,
            v.rule_guard,
            v.rule_cond,
            v.field_guard.node,
            v.field_guard_call,
        ];
        if let Some(opnode) = v.raw.op_node {
            ev_ids.push(opnode);
        }
        ev_ids.extend(v.origin.chain.iter().copied());
        ev_ids.extend(v.origin.symbols.iter().copied());
        ev_ids.extend(v.raw.left..=v.raw.right);
        ev_ids.extend(seq_assign_nodes.iter().copied());
        unique_ids(&mut ev_ids);
        increment_evidence.push(json!({
            "node_id": v.raw.node,
            "kind": "sequence_increment",
            "field": v.raw.field,
            "step": v.raw.step,
            "operator_node_id": v.raw.op_node,
            "comparison_node_id": v.cmp_node,
            "comparison_operator": v.cmp_op,
            "other_operand_node_id": v.other,
            "command_expression_chain": v.origin.chain,
            "command_symbols": v.origin.symbols,
            "sequence_guard_node_id": v.rule_guard,
            "sequence_guard_condition_node_id": v.rule_cond,
            "sequence_guard_error_code": v.rule_error,
            "field_guard_node_id": v.field_guard.node,
            "field_helper_call_node_id": v.field_guard_call,
            "guards": guard_json(&m, &v.dom, &guard_map),
            "state_seq_write_node_ids": seq_assign_nodes,
            "safe_range": {"min": safe_min, "max": safe_max},
            "evidence": ev_ids,
            "conditional": true,
            "condition": "holds only on reachable valid state where command seq was checked as a safe integer and state.seq is assigned only after this guard passes",
        }));
    }
    for v in &ver_valid {
        increments_ids.push(v.raw.node);
        let mut ev_ids = vec![
            v.raw.node,
            v.var_decl,
            v.name_node,
            v.map_get.call_node,
            v.map_get.args_node,
            v.non_undefined_guard.node,
        ];
        if let Some(opnode) = v.raw.op_node {
            ev_ids.push(opnode);
        }
        ev_ids.extend(v.map_get.resolution.chain.iter().copied());
        ev_ids.extend(v.map_get.resolution.symbols.iter().copied());
        ev_ids.extend(v.dom.iter().map(|g| g.node));
        ev_ids.extend(v.used_in_rows.iter().copied());
        unique_ids(&mut ev_ids);
        let fr = field_ranges.get(&v.raw.field);
        increment_evidence.push(json!({
            "node_id": v.raw.node,
            "kind": "version_increment",
            "field": v.raw.field,
            "step": v.raw.step,
            "operator_node_id": v.raw.op_node,
            "declarator_node_id": v.var_decl,
            "local_symbol": v.decl_sym,
            "alias_symbol": v.alias_sym,
            "row_lookup_call_node_id": v.map_get.call_node,
            "row_lookup_key_node_id": v.map_get.key_arg,
            "key_guard_node_id": v.key.guard.node,
            "key_helper_call_node_id": v.key.guard_call,
            "non_undefined_guard_node_id": v.non_undefined_guard.node,
            "non_undefined_guard_condition_truth": v.non_undefined_guard.truth,
            "guards": guard_json(&m, &v.dom, &guard_map),
            "used_in_row_object_ids": v.used_in_rows,
            "field_range": fr.map(|r| json!({
                "min": r.min,
                "max": r.max,
                "conditional_upper": r.conditional_upper,
                "basis": r.basis,
                "evidence": r.evidence,
            })),
            "safe_range": {"min": safe_min, "max": safe_max},
            "evidence": ev_ids,
            "conditional": true,
            "condition": "holds only on reachable valid state where the row alias is non-undefined, the row field came from prior constant/+1 writes, and no unguarded key/state mutation occurred",
        }));
    }
    increments_ids.sort_unstable();
    increments_ids.dedup();
    increment_evidence.sort_by_key(|v| v["node_id"].as_u64());

    let field_range_json: Vec<Value> = field_ranges
        .iter()
        .map(|(field, r)| {
            json!({
                "field": field,
                "min": r.min,
                "max": r.max,
                "conditional_upper": r.conditional_upper,
                "basis": r.basis,
                "evidence": r.evidence,
            })
        })
        .collect();

    let safe_fields: Vec<Value> = field_constraints
        .values()
        .filter(|fc| fc.min.is_some() || fc.guard_node.is_some())
        .map(|fc| {
            json!({
                "field": fc.field,
                "min": fc.min,
                "max": fc.max,
                "guard_node_id": fc.guard_node,
                "helper": fc.helper,
                "helper_function_id": fc.helper_fn_id,
                "builtin": fc.builtin,
                "type": fc.type_name,
                "pattern": fc.pattern,
                "evidence": fc.evidence,
            })
        })
        .collect();

    let mut accepted_sorted = accepted_mutations;
    accepted_sorted.sort_by_key(|v| v["node_id"].as_u64());

    Ok(json!({
        "rows": row_ids,
        "increments": increments_ids,
        "evidence": {
            "conditional": true,
            "condition": "All inferences are conditional on reachable valid state: initialState starts with seq=0 and rows=new Map(); every accepted command passes the graph guards in evidence; state.rows changes only through the accepted guarded set/delete calls; state.seq is assigned only from the guarded command seq after the sequence-rule guard; row literals and state are not otherwise mutated. Bypassing guards or externally mutating state invalidates these claims.",
            "graph": {
                "node_count": m.nodes.len(),
                "edge_count": m.edge_count,
                "reduce_function_id": reduce_id,
                "reduce_body_id": reduce_body,
                "state_symbol": state_sym,
                "command_symbol": command_sym,
                "map_field": map_field,
                "sequence_field": seq_field,
            },
            "safe_integer": {
                "min": safe_min,
                "max": safe_max,
                "contract_evidence": safe["evidence"],
                "graph_bound_value_node_ids": if min_nodes.is_empty() { max_nodes.clone() } else {
                    let mut ids = max_nodes.clone(); ids.extend(min_nodes.iter().copied()); unique_ids(&mut ids); ids
                },
                "fields": safe_fields,
            },
            "record_shape": {
                "fields": shape_set.iter().cloned().collect::<Vec<_>>(),
                "stable_across_map_set_calls": true,
                "field_ranges": field_range_json,
                "rows": row_evidence,
            },
            "increments": increment_evidence,
            "mutations": {
                "accepted": accepted_sorted,
                "rejected": [],
                "policy": "any unrecognised state, map, row-field, subscript, augmented, update or aliasing mutation is rejected before inference returns",
            },
            "initial_state": {
                "fields": init_fields,
                "conditional": true,
            },
        }
    }))
}
