//! Derive a reviewable protocol contract from an aperture graph.
//!
//! Everything reported here is read from the graph.  The only structural
//! anchors are the CommonJS `module.exports` entry points (`reduce`,
//! `initialState`) and JavaScript syntax; protocol strings, field names,
//! regexes, integer bounds, result types and error codes are all extracted.
//! Raw syntactic sites are kept under `observations`; rules that the reducer
//! actually enforces by rejecting a command are kept under `constraints`.
//! Every item carries the graph node ids that support it.

use serde_json::{json, Value};

type R<T> = Result<T, String>;
type IntegerEvidence = (i64, Option<String>, usize, usize, Vec<usize>);
type PatternEvidence = (String, Option<String>, usize, usize, usize, Vec<usize>);
type WriteEvidence = (
    std::collections::BTreeSet<String>,
    std::collections::BTreeSet<usize>,
    Vec<Value>,
);

struct Model<'a> {
    nodes: &'a [Value],
    kids: Vec<Vec<usize>>,
    binds: Vec<Option<usize>>,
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
        let mut bindings: Vec<Option<usize>> = Vec::new();
        let mut parent: Vec<Option<usize>> = vec![None; nodes.len()];
        for e in edges {
            let i = e["src"].as_u64().ok_or("source")? as usize;
            let j = e["tgt"].as_u64().ok_or("target")? as usize;
            if i >= nodes.len() || j >= nodes.len() {
                return Err("endpoint".into());
            }
            if e["type"] == "binds_to" {
                if let Some(old) = bindings.get(i) {
                    if old.is_some() {
                        return Err("duplicate binding".into());
                    }
                }
                while bindings.len() <= i {
                    bindings.push(None);
                }
                bindings[i] = Some(j);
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
        bindings.resize(nodes.len(), None);
        let mut depth = vec![0usize; nodes.len()];
        for (i, n) in nodes.iter().enumerate() {
            if i > 0 {
                let p = parent[i].ok_or("orphan")?;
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
    fn op(&self, i: usize) -> Option<&str> {
        let j = self.kids[i]
            .iter()
            .copied()
            .find(|&j| self.nodes[j]["attrs"]["field"] == "operator")?;
        self.tok(j)
    }
    fn unparen(&self, mut i: usize) -> usize {
        while self.k(i) == "parenthesized_expression" {
            match self.named(i).into_iter().next() {
                Some(j) => i = j,
                None => break,
            }
        }
        i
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
        if found {
            Some(out)
        } else {
            None
        }
    }
    fn regex_pattern(&self, i: usize) -> Option<(String, usize, usize)> {
        let i = self.unparen(i);
        if self.k(i) != "regex" {
            return None;
        }
        let pat = self.kids[i]
            .iter()
            .copied()
            .find(|&j| self.k(j) == "regex_pattern")?;
        Some((self.tok(pat)?.to_owned(), i, pat))
    }
    /// Resolve a member chain to its base symbol/name and property names.
    fn expr_path(&self, i: usize) -> Option<(Option<usize>, Option<String>, Vec<String>)> {
        let i = self.unparen(i);
        match self.k(i) {
            "identifier" => Some((self.sym(i), self.tok(i).map(|s| s.to_owned()), Vec::new())),
            "member_expression" => {
                let n = self.named(i);
                if n.len() < 2 {
                    return None;
                }
                let (base, token, mut props) = self.expr_path(n[0])?;
                props.push(self.tok(n[1])?.to_owned());
                Some((base, token, props))
            }
            _ => None,
        }
    }
}

#[derive(Clone)]
struct ConstInfo {
    expr: usize,
    name_node: usize,
    decl_node: usize,
}

struct LocalField {
    field: String,
}

struct HelperFact {
    name: String,
    function_id: usize,
    param_name: Option<String>,
    param_symbol: usize,
    type_name: Option<String>,
    pattern: Option<String>,
    regex_node: Option<usize>,
    regex_pattern_node: Option<usize>,
    regex_constant: Option<String>,
    regex_constant_node: Option<usize>,
    builtin: Option<String>,
    builtin_node: Option<usize>,
    min: Option<i64>,
    max: Option<i64>,
    min_constant: Option<String>,
    max_constant: Option<String>,
    min_node: Option<usize>,
    max_node: Option<usize>,
    min_inclusive: Option<bool>,
    max_inclusive: Option<bool>,
    bounds: Vec<Value>,
    evidence: Vec<usize>,
}

impl HelperFact {
    fn to_value(&self) -> Value {
        json!({
            "name": self.name,
            "function_id": self.function_id,
            "parameter": {"name": self.param_name, "symbol": self.param_symbol},
            "type": self.type_name,
            "pattern": self.pattern,
            "regex_node_id": self.regex_node,
            "regex_pattern_node_id": self.regex_pattern_node,
            "regex_constant": self.regex_constant,
            "regex_constant_node_id": self.regex_constant_node,
            "builtin": self.builtin,
            "builtin_node_id": self.builtin_node,
            "min": self.min,
            "max": self.max,
            "min_constant": self.min_constant,
            "max_constant": self.max_constant,
            "min_node_id": self.min_node,
            "max_node_id": self.max_node,
            "bounds": self.bounds,
            "evidence": self.evidence,
        })
    }
}

struct Analyzer<'a> {
    m: Model<'a>,
    functions: std::collections::HashMap<String, usize>,
    consts: std::collections::HashMap<String, ConstInfo>,
    exports: Vec<(String, String)>, // export name -> function name
    reduce_id: usize,
    reduce_body: usize,
    state_param: (Option<String>, usize, usize), // source name (if retained), node id, symbol
    command_param: (Option<String>, usize, usize), // source name (if retained), node id, symbol
    field_map: std::collections::HashMap<usize, LocalField>,
    init_map: std::collections::HashMap<usize, usize>,
    error_helpers: std::collections::HashSet<String>,
    state_role: String,
}

impl<'a> Analyzer<'a> {
    fn new(g: &'a Value) -> R<Self> {
        let m = Model::parse(g)?;
        let items = m.named(0);
        let mut functions = std::collections::HashMap::new();
        let mut consts = std::collections::HashMap::new();
        let mut exports = Vec::new();

        for &i in &items {
            match m.k(i) {
                "function_declaration" => {
                    let n = m.named(i);
                    if n.len() >= 3 && m.k(n[0]) == "identifier" {
                        if let Some(name) = m.tok(n[0]) {
                            functions.insert(name.to_owned(), i);
                        }
                    }
                }
                "variable_declaration" => {
                    for d in m.named(i) {
                        if m.k(d) != "variable_declarator" {
                            continue;
                        }
                        let dn = m.named(d);
                        if dn.len() >= 2 && m.k(dn[0]) == "identifier" {
                            if let Some(name) = m.tok(dn[0]) {
                                consts.insert(
                                    name.to_owned(),
                                    ConstInfo {
                                        expr: dn[1],
                                        name_node: dn[0],
                                        decl_node: d,
                                    },
                                );
                            }
                        }
                    }
                }
                "expression_statement" => {
                    let n = m.named(i);
                    if n.len() != 1 || m.k(n[0]) != "assignment_expression" {
                        continue;
                    }
                    let an = m.named(n[0]);
                    if an.len() != 2 {
                        continue;
                    }
                    if let Some((sym, base, props)) = m.expr_path(an[0]) {
                        if sym.is_none()
                            && base.as_deref() == Some("module")
                            && props == ["exports"]
                            && m.k(an[1]) == "object"
                        {
                            for p in m.named(an[1]) {
                                if m.k(p) != "pair" {
                                    continue;
                                }
                                let pn = m.named(p);
                                if pn.len() != 2 {
                                    continue;
                                }
                                if let (Some(k), Some(v)) = (m.tok(pn[0]), m.tok(pn[1])) {
                                    exports.push((k.to_owned(), v.to_owned()));
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        let reduce_id = exports
            .iter()
            .find(|(k, _)| k == "reduce")
            .and_then(|(_, f)| functions.get(f).copied())
            .or_else(|| functions.get("reduce").copied())
            .ok_or("missing reduce export")?;
        let rn = m.named(reduce_id);
        if rn.len() < 3 || m.k(rn[2]) != "statement_block" {
            return Err("reduce shape".into());
        }
        let reduce_body = rn[2];
        let params = Self::params(&m, rn[1])?;
        if params.len() < 2 {
            return Err("reduce parameters".into());
        }
        let state_param = params[0].clone();
        let command_param = params[1].clone();

        // Discover error-reply helpers: functions returning an object with
        // type "error" and a code property copied from their parameter.
        let mut error_helpers = std::collections::HashSet::new();
        for (name, &fid) in &functions {
            let fnodes = m.named(fid);
            if fnodes.len() < 3 {
                continue;
            }
            let fparams = match Self::params(&m, fnodes[1]) {
                Ok(p) => p,
                Err(_) => continue,
            };
            if fparams.is_empty() || m.k(fnodes[2]) != "statement_block" {
                continue;
            }
            let psym = fparams[0].2;
            for st in m.named(fnodes[2]) {
                if m.k(st) != "return_statement" {
                    continue;
                }
                let sn = m.named(st);
                if sn.is_empty() || m.k(sn[0]) != "object" {
                    continue;
                }
                let mut is_error = false;
                let mut code_from_param = false;
                for p in m.named(sn[0]) {
                    let pn = m.named(p);
                    if pn.len() != 2 || m.k(p) != "pair" {
                        continue;
                    }
                    let key = m.tok(pn[0]).unwrap_or("");
                    if key == "type" && m.string_val(pn[1]).as_deref() == Some("error") {
                        is_error = true;
                    }
                    if key == "code" && m.k(pn[1]) == "identifier" && m.sym(pn[1]) == Some(psym) {
                        code_from_param = true;
                    }
                }
                if is_error && code_from_param {
                    error_helpers.insert(name.clone());
                }
            }
        }

        let mut a = Self {
            m,
            functions,
            consts,
            exports,
            reduce_id,
            reduce_body,
            state_role: "state".into(),
            state_param,
            command_param,
            field_map: std::collections::HashMap::new(),
            init_map: std::collections::HashMap::new(),
            error_helpers,
        };
        a.scan_reduce_locals(a.reduce_body, 0);
        Ok(a)
    }

    fn params(m: &Model, params_node: usize) -> R<Vec<(Option<String>, usize, usize)>> {
        let mut out = Vec::new();
        for p in m.named(params_node) {
            if m.k(p) != "required_parameter" {
                continue;
            }
            let pn = m.named(p);
            if pn.len() != 1 || m.k(pn[0]) != "identifier" {
                return Err("parameter shape".into());
            }
            let id = pn[0];
            let name = m.tok(id).map(|s| s.to_owned());
            let sym = m.sym(id).unwrap_or(id);
            out.push((name, id, sym));
        }
        Ok(out)
    }

    fn scan_reduce_locals(&mut self, i: usize, depth: usize) {
        if depth > 80 {
            return;
        }
        if self.m.k(i) == "variable_declarator" {
            let n = self.m.named(i);
            if n.len() >= 2 && self.m.k(n[0]) == "identifier" {
                if let Some(sym) = self.m.sym(n[0]) {
                    self.init_map.insert(sym, n[1]);
                    let v = self.m.unparen(n[1]);
                    if self.m.k(v) == "member_expression" {
                        let vn = self.m.named(v);
                        if vn.len() >= 2
                            && self.m.k(vn[0]) == "identifier"
                            && self.m.sym(vn[0]) == Some(self.command_param.2)
                        {
                            if let Some(field) = self.m.tok(vn[1]) {
                                self.field_map.insert(
                                    sym,
                                    LocalField {
                                        field: field.to_owned(),
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
        let kids = self.m.named(i);
        for j in kids {
            self.scan_reduce_locals(j, depth + 1);
        }
    }

    fn field_of_expr(&self, i: usize) -> Option<String> {
        let i = self.m.unparen(i);
        match self.m.k(i) {
            "identifier" => {
                let sym = self.m.sym(i)?;
                if sym == self.command_param.2 {
                    return Some("$command".into());
                }
                if let Some(l) = self.field_map.get(&sym) {
                    return Some(l.field.clone());
                }
                None
            }
            "member_expression" => {
                let n = self.m.named(i);
                if n.len() >= 2
                    && self.m.k(n[0]) == "identifier"
                    && self.m.sym(n[0]) == Some(self.command_param.2)
                {
                    return self.m.tok(n[1]).map(|s| s.to_owned());
                }
                None
            }
            _ => None,
        }
    }

    fn int_value(&self, i: usize, depth: usize) -> Option<(i64, usize)> {
        if depth > 16 {
            return None;
        }
        let i = self.m.unparen(i);
        match self.m.k(i) {
            "number" => {
                let t = self.m.tok(i)?;
                if t.ends_with('n') || t.starts_with("0x") || t.starts_with("0X") {
                    return None;
                }
                t.parse::<i64>().ok().map(|v| (v, i))
            }
            "unary_expression" => {
                if self.m.op(i) != Some("-") {
                    return None;
                }
                let n = self.m.named(i);
                let (v, leaf) = self.int_value(*n.first()?, depth + 1)?;
                v.checked_neg().map(|x| (x, leaf))
            }
            "identifier" => {
                let name = self.m.tok(i)?;
                let c = self.consts.get(name)?;
                let (v, _) = self.int_value(c.expr, depth + 1)?;
                Some((v, i))
            }
            _ => None,
        }
    }

    fn int_with_meta(&self, i: usize) -> Option<IntegerEvidence> {
        let i = self.m.unparen(i);
        if self.m.k(i) == "identifier" {
            let name = self.m.tok(i)?.to_owned();
            let c = self.consts.get(&name)?;
            let (v, leaf) = self.int_value(c.expr, 0)?;
            let mut ev = vec![i, c.name_node, c.decl_node, c.expr, leaf];
            ev.sort_unstable();
            ev.dedup();
            Some((v, Some(name), i, leaf, ev))
        } else {
            let (v, leaf) = self.int_value(i, 0)?;
            let mut ev = vec![i, leaf];
            ev.sort_unstable();
            ev.dedup();
            Some((v, None, i, leaf, ev))
        }
    }

    fn regex_const(&self, i: usize) -> Option<PatternEvidence> {
        let i = self.m.unparen(i);
        if self.m.k(i) == "identifier" {
            let name = self.m.tok(i)?.to_owned();
            let c = self.consts.get(&name)?;
            let (pat, regex_node, pat_node) = self.m.regex_pattern(c.expr)?;
            let mut ev = vec![i, c.name_node, c.decl_node, regex_node, pat_node];
            ev.sort_unstable();
            ev.dedup();
            Some((pat, Some(name), c.name_node, regex_node, pat_node, ev))
        } else {
            let (pat, regex_node, pat_node) = self.m.regex_pattern(i)?;
            let mut ev = vec![regex_node, pat_node];
            ev.sort_unstable();
            ev.dedup();
            Some((pat, None, regex_node, regex_node, pat_node, ev))
        }
    }

    fn is_param(&self, i: usize, param_sym: usize) -> bool {
        let i = self.m.unparen(i);
        self.m.k(i) == "identifier" && self.m.sym(i) == Some(param_sym)
    }

    fn analyze_helper(&mut self, name: &str, func_id: usize) -> R<HelperFact> {
        let fnodes = self.m.named(func_id);
        if fnodes.len() < 3 {
            return Err("helper shape".into());
        }
        let params = Self::params(&self.m, fnodes[1])?;
        if params.is_empty() {
            return Err("helper parameter".into());
        }
        let (pname, pnode, psym) = params[0].clone();
        let mut f = HelperFact {
            name: name.to_owned(),
            function_id: func_id,
            param_name: pname,
            param_symbol: psym,
            type_name: None,
            pattern: None,
            regex_node: None,
            regex_pattern_node: None,
            regex_constant: None,
            regex_constant_node: None,
            builtin: None,
            builtin_node: None,
            min: None,
            max: None,
            min_constant: None,
            max_constant: None,
            min_node: None,
            max_node: None,
            min_inclusive: None,
            max_inclusive: None,
            bounds: Vec::new(),
            evidence: vec![func_id, pnode],
        };
        if self.m.k(fnodes[2]) != "statement_block" {
            return Err("helper body".into());
        }
        for st in self.m.named(fnodes[2]) {
            if self.m.k(st) == "return_statement" {
                let sn = self.m.named(st);
                if let Some(&expr) = sn.first() {
                    self.scan_helper_expr(expr, psym, &mut f, 0);
                }
            }
        }
        f.evidence.sort_unstable();
        f.evidence.dedup();
        Ok(f)
    }

    fn add_bound(
        &mut self,
        f: &mut HelperFact,
        which: &str,
        (value, constant, expr_node, leaf, ev): IntegerEvidence,
        op: &str,
        cmp_node: usize,
    ) {
        let inclusive = matches!(op, ">=" | "<=" | "==" | "===");
        let entry = json!({
            "bound": which,
            "value": value,
            "constant": constant,
            "operator": op,
            "inclusive": inclusive,
            "node_id": cmp_node,
            "expression_node_id": expr_node,
            "value_node_id": leaf,
            "evidence": ev,
        });
        f.bounds.push(entry);
        if which == "min" {
            f.min = Some(value);
            f.min_constant = constant;
            f.min_node = Some(expr_node);
            f.min_inclusive = Some(inclusive);
        } else {
            f.max = Some(value);
            f.max_constant = constant;
            f.max_node = Some(expr_node);
            f.max_inclusive = Some(inclusive);
        }
        f.evidence.extend(ev);
        f.evidence.push(cmp_node);
    }

    fn bound_compare(
        &mut self,
        left: usize,
        right: usize,
        op: &str,
        psym: usize,
        cmp_node: usize,
        f: &mut HelperFact,
    ) {
        let l = self.m.unparen(left);
        let r = self.m.unparen(right);
        let reverse = match op {
            ">=" => Some("<="),
            ">" => Some("<"),
            "<=" => Some(">="),
            "<" => Some(">"),
            "===" => Some("==="),
            "==" => Some("=="),
            _ => None,
        };
        if self.is_param(l, psym) {
            if let Some((v, k, e, leaf, ev)) = self.int_with_meta(r) {
                let which = match op {
                    ">=" | ">" | "===" | "==" => "min",
                    "<=" | "<" => "max",
                    _ => return,
                };
                let mut all = ev;
                all.extend_from_slice(&[cmp_node, l, r]);
                all.sort_unstable();
                all.dedup();
                self.add_bound(f, which, (v, k, e, leaf, all), op, cmp_node);
            }
        } else if self.is_param(r, psym) {
            if let (Some(rop), Some((v, k, e, leaf, ev))) = (reverse, self.int_with_meta(l)) {
                let which = match rop {
                    ">=" | ">" | "===" | "==" => "min",
                    "<=" | "<" => "max",
                    _ => return,
                };
                let mut all = ev;
                all.extend_from_slice(&[cmp_node, l, r]);
                all.sort_unstable();
                all.dedup();
                self.add_bound(f, which, (v, k, e, leaf, all), rop, cmp_node);
            }
        }
    }

    fn scan_helper_expr(&mut self, i: usize, psym: usize, f: &mut HelperFact, depth: usize) {
        if depth > 80 {
            return;
        }
        let i = self.m.unparen(i);
        match self.m.k(i) {
            "binary_expression" => {
                let op = self.m.op(i).unwrap_or("").to_owned();
                let n = self.m.named(i);
                if op == "&&" || op == "||" {
                    for j in n {
                        self.scan_helper_expr(j, psym, f, depth + 1);
                    }
                    return;
                }
                if n.len() < 2 {
                    return;
                }
                let (l, r) = (self.m.unparen(n[0]), self.m.unparen(n[1]));
                // typeof param === "string" / "number"
                if self.m.k(l) == "unary_expression"
                    && self.m.op(l) == Some("typeof")
                    && self.m.named(l).len() == 1
                    && self.is_param(self.m.named(l)[0], psym)
                {
                    if let Some(s) = self.m.string_val(r) {
                        if op == "===" || op == "==" {
                            f.type_name = Some(s);
                            f.evidence.extend([i, l, r]);
                            return;
                        }
                    }
                }
                // Number.isSafeInteger(param) etc handled in calls; bounds here.
                self.bound_compare(l, r, &op, psym, i, f);
                f.evidence.push(i);
            }
            "unary_expression" => {
                let n = self.m.named(i);
                if let Some(&arg) = n.first() {
                    self.scan_helper_expr(arg, psym, f, depth + 1);
                }
            }
            "call_expression" => {
                let n = self.m.named(i);
                if n.len() < 2 {
                    return;
                }
                let callee = self.m.unparen(n[0]);
                let args = self.m.named(n[1]);
                if args.is_empty() {
                    return;
                }
                let arg_sym = self.m.unparen(args[0]);
                let arg_is_param = self.is_param(arg_sym, psym);
                if let Some((sym, base, props)) = self.m.expr_path(callee) {
                    if sym.is_none()
                        && base.as_deref() == Some("Number")
                        && props == ["isSafeInteger"]
                    {
                        if arg_is_param {
                            f.builtin = Some("Number.isSafeInteger".into());
                            f.builtin_node = Some(i);
                            f.evidence.extend([i, callee, arg_sym]);
                            if f.type_name.is_none() {
                                f.type_name = Some("number".into());
                            }
                        }
                        return;
                    }
                    if props.len() == 1 && props[0] == "test" && arg_is_param {
                        let receiver = n[0];
                        let receiver_named = self.m.named(receiver);
                        if let Some(&obj) = receiver_named.first() {
                            if let Some((pat, con, con_node, regex_node, pat_node, ev)) =
                                self.regex_const(obj)
                            {
                                f.pattern = Some(pat);
                                f.regex_node = Some(regex_node);
                                f.regex_pattern_node = Some(pat_node);
                                f.regex_constant = con;
                                f.regex_constant_node = Some(con_node);
                                f.evidence.extend(ev);
                                f.evidence.extend([i, callee, arg_sym]);
                                return;
                            }
                        }
                    }
                }
                // Recurse into arguments in case a helper wraps a checker.
                for a in args {
                    self.scan_helper_expr(a, psym, f, depth + 1);
                }
            }
            _ => {}
        }
    }

    fn condition_call_check(
        &self,
        i: usize,
        neg: bool,
        checks: &mut Vec<Value>,
        ev: &mut std::collections::BTreeSet<usize>,
    ) {
        let n = self.m.named(i);
        if n.len() < 2 {
            return;
        }
        let callee = self.m.unparen(n[0]);
        let args = self.m.named(n[1]);
        let arg0 = args.first().copied();
        let arg_field = arg0.and_then(|a| self.field_of_expr(a));
        let mut ids = vec![i];
        if let Some(a) = arg0 {
            ids.push(a);
        }
        if self.m.k(callee) == "identifier" {
            if let Some(name) = self.m.tok(callee) {
                let mut cids = ids.clone();
                cids.push(callee);
                if let Some(&fid) = self.functions.get(name) {
                    cids.push(fid);
                }
                cids.sort_unstable();
                cids.dedup();
                ev.extend(cids.iter().copied());
                checks.push(json!({
                    "kind": "helper_call",
                    "function": name,
                    "field": arg_field,
                    "negated": neg,
                    "node_id": i,
                    "callee_node_id": callee,
                    "evidence": cids,
                }));
                return;
            }
        }
        if let Some((sym, base, props)) = self.m.expr_path(callee) {
            let method = props.last().cloned().unwrap_or_default();
            let receiver_props = if props.is_empty() {
                Vec::new()
            } else {
                props[..props.len() - 1].to_vec()
            };
            let mut cids = ids.clone();
            cids.push(callee);
            ev.extend(cids.iter().copied());
            if sym.is_none() && base.as_deref() == Some("Array") && props == ["isArray"] {
                checks.push(json!({
                    "kind": "array_rejection",
                    "field": arg_field,
                    "subject": arg_field,
                    "call": "Array.isArray",
                    "node_id": i,
                    "evidence": cids,
                }));
            } else if sym.is_none()
                && base.as_deref() == Some("Number")
                && props == ["isSafeInteger"]
            {
                checks.push(json!({
                    "kind": "safe_integer_builtin",
                    "field": arg_field,
                    "call": "Number.isSafeInteger",
                    "node_id": i,
                    "evidence": cids,
                }));
            } else if sym == Some(self.state_param.2) && !props.is_empty() {
                let mut path_parts = vec![self.state_role.clone()];
                path_parts.extend(props.iter().cloned());
                let path = path_parts.join(".");
                checks.push(json!({
                    "kind": "state_method",
                    "path": path,
                    "method": method,
                    "field": arg_field,
                    "negated": neg,
                    "node_id": i,
                    "evidence": cids,
                }));
            } else {
                let base_label = if sym == Some(self.state_param.2) {
                    self.state_role.clone()
                } else {
                    base.clone().unwrap_or_else(|| "global".into())
                };
                let path = if receiver_props.is_empty() {
                    format!("{}.{}", base_label, method)
                } else {
                    format!("{}.{}.{}", base_label, receiver_props.join("."), method)
                };
                checks.push(json!({
                    "kind": "method_call",
                    "path": path,
                    "method": method,
                    "field": arg_field,
                    "negated": neg,
                    "node_id": i,
                    "evidence": cids,
                }));
            }
        }
    }

    fn analyze_condition(
        &self,
        i: usize,
        neg: bool,
        checks: &mut Vec<Value>,
        cmps: &mut Vec<Value>,
        ev: &mut std::collections::BTreeSet<usize>,
        depth: usize,
    ) {
        if depth > 80 {
            return;
        }
        let i = self.m.unparen(i);
        match self.m.k(i) {
            "binary_expression" => {
                let op = self.m.op(i).unwrap_or("").to_owned();
                let n = self.m.named(i);
                if n.len() < 2 {
                    return;
                }
                if op == "&&" || op == "||" {
                    self.analyze_condition(n[0], neg, checks, cmps, ev, depth + 1);
                    self.analyze_condition(n[1], neg, checks, cmps, ev, depth + 1);
                    return;
                }
                let (l, r) = (self.m.unparen(n[0]), self.m.unparen(n[1]));
                ev.extend([i, l, r]);

                // String literal comparison against a command field/local.
                let mut literal_cmp = None;
                if let Some(field) = self.field_of_expr(l) {
                    if let Some(val) = self.m.string_val(r) {
                        literal_cmp = Some((field, op.clone(), val, l, r));
                    }
                }
                if literal_cmp.is_none() {
                    if let Some(field) = self.field_of_expr(r) {
                        if let Some(val) = self.m.string_val(l) {
                            let rev = match op.as_str() {
                                "===" => "===",
                                "!==" => "!==",
                                "==" => "==",
                                "!=" => "!=",
                                "<" => ">",
                                ">" => "<",
                                "<=" => ">=",
                                ">=" => "<=",
                                other => other,
                            };
                            literal_cmp = Some((field, rev.to_owned(), val, r, l));
                        }
                    }
                }
                if let Some((field, cop, val, fexpr, snode)) = literal_cmp {
                    let mut cids = vec![i, fexpr, snode];
                    cids.sort_unstable();
                    cids.dedup();
                    let item = json!({
                        "field": field,
                        "operator": cop,
                        "value": val,
                        "node_id": i,
                        "field_node_id": fexpr,
                        "string_node_id": snode,
                        "negated": neg,
                        "evidence": cids,
                    });
                    cmps.push(item.clone());
                    checks.push(json!({
                        "kind": "literal_compare",
                        "field": field,
                        "operator": cop,
                        "value": val,
                        "negated": neg,
                        "node_id": i,
                        "evidence": cids,
                    }));
                }

                // typeof x <op> "type"
                let mut typeof_done = false;
                let check_typeof = |side_expr: usize, other: usize, op: &str| -> Option<Value> {
                    let se = self.m.unparen(side_expr);
                    if self.m.k(se) == "unary_expression" && self.m.op(se) == Some("typeof") {
                        let sn = self.m.named(se);
                        if sn.len() == 1 {
                            if let (Some(field), Some(t)) =
                                (self.field_of_expr(sn[0]), self.m.string_val(other))
                            {
                                let mut cids = vec![i, se, sn[0], other];
                                cids.sort_unstable();
                                cids.dedup();
                                return Some(json!({
                                    "kind": "field_type",
                                    "field": field,
                                    "operator": op,
                                    "value": t,
                                    "node_id": i,
                                    "evidence": cids,
                                }));
                            }
                        }
                    }
                    None
                };
                if let Some(c) = check_typeof(l, r, &op) {
                    checks.push(c);
                    typeof_done = true;
                } else if let Some(c) = check_typeof(r, l, &op) {
                    checks.push(c);
                    typeof_done = true;
                }
                let _ = typeof_done;

                // null comparison against the command itself (shape guard)
                let null_side = if self.m.k(l) == "null" {
                    Some((r, l))
                } else if self.m.k(r) == "null" {
                    Some((l, r))
                } else {
                    None
                };
                if let Some((field_expr, null_node)) = null_side {
                    if let Some(field) = self.field_of_expr(field_expr) {
                        if matches!(op.as_str(), "===" | "==" | "!==" | "!=") {
                            let mut cids = vec![i, field_expr, null_node];
                            cids.sort_unstable();
                            cids.dedup();
                            checks.push(json!({
                                "kind": "shape",
                                "check": if op.starts_with("===") || op == "==" { "non_null" } else { "null" },
                                "field": field,
                                "operator": op,
                                "node_id": i,
                                "evidence": cids,
                            }));
                        }
                    }
                }

                // state counter sequence comparison: field !== state.seq + N
                let counter = |expr: usize| -> Option<(String, String, i64)> {
                    let e = self.m.unparen(expr);
                    if self.m.k(e) != "binary_expression" {
                        return None;
                    }
                    let cop = self.m.op(e).unwrap_or("");
                    let en = self.m.named(e);
                    if en.len() < 2 || (cop != "+" && cop != "-") {
                        return None;
                    }
                    let (base_sym, _, props) = self.m.expr_path(en[0])?;
                    if base_sym != Some(self.state_param.2) || props.is_empty() {
                        return None;
                    }
                    let (v, _) = self.int_value(en[1], 0)?;
                    let delta = if cop == "-" { -v } else { v };
                    Some((
                        format!("{}.{}", self.state_role, props.join(".")),
                        self.state_role.clone(),
                        delta,
                    ))
                };
                if let Some(field) = self.field_of_expr(l) {
                    if let Some((path, _, step)) = counter(r) {
                        let mut cids = vec![i, l, r];
                        cids.sort_unstable();
                        cids.dedup();
                        checks.push(json!({
                            "kind": "counter_sequence",
                            "field": field,
                            "counter_path": path,
                            "step": step,
                            "operator": op,
                            "node_id": i,
                            "evidence": cids,
                        }));
                    }
                } else if let Some(field) = self.field_of_expr(r) {
                    if let Some((path, _, step)) = counter(l) {
                        let mut cids = vec![i, l, r];
                        cids.sort_unstable();
                        cids.dedup();
                        checks.push(json!({
                            "kind": "counter_sequence",
                            "field": field,
                            "counter_path": path,
                            "step": step,
                            "operator": op,
                            "node_id": i,
                            "evidence": cids,
                        }));
                    }
                }

                // local initialized by a state lookup compared with undefined
                if self.m.k(l) == "identifier" && self.m.k(r) == "undefined" {
                    if let Some(&init) = self.init_map.get(&self.m.sym(l).unwrap_or(usize::MAX)) {
                        let init_u = self.m.unparen(init);
                        if self.m.k(init_u) == "call_expression" {
                            let cn = self.m.named(init_u);
                            if cn.len() >= 2 {
                                let callee = self.m.unparen(cn[0]);
                                if let Some((_, base, props)) = self.m.expr_path(callee) {
                                    let method = props.last().cloned().unwrap_or_default();
                                    let args = self.m.named(cn[1]);
                                    let arg_field =
                                        args.first().and_then(|a| self.field_of_expr(*a));
                                    let base_label = if self.m.expr_path(callee).map(|x| x.0)
                                        == Some(Some(self.state_param.2))
                                        || base.as_deref() == Some("state")
                                    {
                                        self.state_role.clone()
                                    } else {
                                        base.clone().unwrap_or_else(|| "local".into())
                                    };
                                    let path = format!("{}.{}", base_label, props.join("."));
                                    let mut cids = vec![i, l, r, init_u, callee];
                                    cids.sort_unstable();
                                    cids.dedup();
                                    checks.push(json!({
                                        "kind": "state_lookup",
                                        "path": path,
                                        "method": method,
                                        "field": arg_field,
                                        "operator": op,
                                        "other": "undefined",
                                        "node_id": i,
                                        "evidence": cids,
                                    }));
                                }
                            }
                        }
                    }
                }
            }
            "unary_expression" => {
                if self.m.op(i) == Some("!") {
                    let n = self.m.named(i);
                    if let Some(&arg) = n.first() {
                        self.analyze_condition(arg, !neg, checks, cmps, ev, depth + 1);
                    }
                }
            }
            "call_expression" => {
                self.condition_call_check(i, neg, checks, ev);
            }
            _ => {}
        }
    }

    fn direct_error_in_return(
        &self,
        i: usize,
        depth: usize,
        seen: &mut std::collections::BTreeSet<usize>,
    ) -> Option<(String, usize, usize, Vec<usize>, String)> {
        if depth > 40 {
            return None;
        }
        let i = self.m.unparen(i);
        if !seen.insert(i) {
            return None;
        }
        if self.m.k(i) == "call_expression" {
            let n = self.m.named(i);
            if n.len() >= 2 && self.m.k(n[0]) == "identifier" {
                if let Some(name) = self.m.tok(n[0]) {
                    if self.error_helpers.contains(name) {
                        if let Some(&arg) = self.m.named(n[1]).first() {
                            if let Some(code) = self.m.string_val(arg) {
                                let mut ev = vec![i];
                                let mut p = i;
                                for _ in 0..16 {
                                    match self.m.binds.get(p).copied().flatten() {
                                        Some(q) if q < self.m.nodes.len() && q != p => {
                                            ev.push(q);
                                            p = q;
                                        }
                                        _ => break,
                                    }
                                }
                                ev.extend([n[0], arg]);
                                ev.sort_unstable();
                                ev.dedup();
                                return Some((code, i, arg, ev, name.to_owned()));
                            }
                        }
                    }
                }
            }
        }
        if self.m.k(i) == "object" {
            let mut is_error = false;
            let mut code: Option<(String, usize)> = None;
            for p in self.m.named(i) {
                let pn = self.m.named(p);
                if pn.len() != 2 || self.m.k(p) != "pair" {
                    continue;
                }
                let key = self.m.tok(pn[0]).unwrap_or("");
                if key == "type" && self.m.string_val(pn[1]).as_deref() == Some("error") {
                    is_error = true;
                }
                if key == "code" {
                    if let Some(c) = self.m.string_val(pn[1]) {
                        code = Some((c, pn[1]));
                    }
                }
            }
            if is_error {
                if let Some((c, snode)) = code {
                    let mut ev = vec![i, snode];
                    ev.sort_unstable();
                    ev.dedup();
                    return Some((c, i, snode, ev, "inline".into()));
                }
            }
        }
        for j in self.m.named(i) {
            if let Some(found) = self.direct_error_in_return(j, depth + 1, seen) {
                return Some(found);
            }
        }
        None
    }

    fn consequence_error(
        &self,
        consequence: usize,
    ) -> Option<(String, usize, usize, Vec<usize>, String)> {
        let block = consequence;
        let statements = if self.m.k(block) == "statement_block" {
            self.m.named(block)
        } else {
            vec![block]
        };
        for st in statements {
            if self.m.k(st) != "return_statement" {
                continue;
            }
            let sn = self.m.named(st);
            if let Some(&expr) = sn.first() {
                let mut seen = std::collections::BTreeSet::new();
                if let Some(found) = self.direct_error_in_return(expr, 0, &mut seen) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn collect_ifs(&self, i: usize, out: &mut Vec<usize>, depth: usize) {
        if depth > 80 {
            return;
        }
        if self.m.k(i) == "if_statement" {
            out.push(i);
        }
        for j in self.m.named(i) {
            self.collect_ifs(j, out, depth + 1);
        }
    }

    fn collect_command_accesses(&self, out: &mut Vec<Value>, _depth: usize) {
        self.walk_command_accesses(self.reduce_body, 0, out);
    }

    fn walk_command_accesses(&self, i: usize, depth: usize, out: &mut Vec<Value>) {
        if depth > 80 {
            return;
        }
        if self.m.k(i) == "member_expression" {
            let n = self.m.named(i);
            if n.len() >= 2
                && self.m.k(n[0]) == "identifier"
                && self.m.sym(n[0]) == Some(self.command_param.2)
            {
                if let Some(field) = self.m.tok(n[1]) {
                    let mut ev = vec![i, n[0], n[1]];
                    ev.sort_unstable();
                    ev.dedup();
                    out.push(json!({
                        "node_id": i,
                        "object_node_id": n[0],
                        "property_node_id": n[1],
                        "object": self.command_param.0,
                        "field": field,
                        "evidence": ev,
                    }));
                }
            }
        }
        for j in self.m.named(i) {
            self.walk_command_accesses(j, depth + 1, out);
        }
    }

    fn collect_reply_objects(&self, roots: &[usize], out: &mut Vec<Value>) {
        for &root in roots {
            self.walk_reply_objects(root, 0, &mut |obj| {
                let mut fields = Vec::new();
                let mut type_val: Option<(String, usize, usize)> = None;
                let mut op_val: Option<(String, usize)> = None;
                let mut ok_val: Option<bool> = None;
                let mut code_param: Option<String> = None;
                let mut ev = vec![obj];
                for p in self.m.named(obj) {
                    let pn = self.m.named(p);
                    if pn.len() != 2 || self.m.k(p) != "pair" {
                        continue;
                    }
                    let key = match self.m.tok(pn[0]) {
                        Some(k) => k.to_owned(),
                        None => continue,
                    };
                    fields.push(key.clone());
                    ev.push(p);
                    ev.push(pn[0]);
                    if key == "type" {
                        if let Some(v) = self.m.string_val(pn[1]) {
                            if let Some(vn) = self.string_fragment_node(pn[1]) {
                                type_val = Some((v, pn[1], vn));
                                ev.push(pn[1]);
                                ev.push(vn);
                            }
                        }
                    } else if key == "op" {
                        if let Some(v) = self.m.string_val(pn[1]) {
                            op_val = Some((v, pn[1]));
                            ev.push(pn[1]);
                            if let Some(vn) = self.string_fragment_node(pn[1]) {
                                ev.push(vn);
                            }
                        }
                    } else if key == "ok" {
                        if self.m.k(pn[1]) == "true" {
                            ok_val = Some(true);
                        } else if self.m.k(pn[1]) == "false" {
                            ok_val = Some(false);
                        }
                    } else if key == "code" && self.m.k(pn[1]) == "identifier" {
                        code_param = self.m.tok(pn[1]).map(|s| s.to_owned());
                    }
                }
                if let Some((t, type_node, type_string_node)) = type_val {
                    ev.sort_unstable();
                    ev.dedup();
                    let mut obj_item = json!({
                        "object_node_id": obj,
                        "type": t,
                        "type_node_id": type_node,
                        "type_string_node_id": type_string_node,
                        "fields": fields,
                        "evidence": ev,
                    });
                    if let Some((op, op_node)) = op_val {
                        obj_item["op"] = json!(op);
                        obj_item["op_node_id"] = json!(op_node);
                    }
                    if let Some(ok) = ok_val {
                        obj_item["ok"] = json!(ok);
                    }
                    if let Some(cp) = code_param {
                        obj_item["code_parameter"] = json!(cp);
                    }
                    out.push(obj_item);
                }
            });
        }
    }

    fn string_fragment_node(&self, i: usize) -> Option<usize> {
        let i = self.m.unparen(i);
        if self.m.k(i) != "string" {
            return None;
        }
        self.m
            .named(i)
            .into_iter()
            .find(|&j| self.m.k(j) == "string_fragment")
    }

    fn walk_reply_objects<F: FnMut(usize)>(&self, i: usize, depth: usize, f: &mut F) {
        if depth > 80 {
            return;
        }
        if self.m.k(i) == "object" {
            f(i);
        }
        for j in self.m.named(i) {
            self.walk_reply_objects(j, depth + 1, f);
        }
    }

    fn collect_error_calls(&self, i: usize, depth: usize, out: &mut Vec<Value>) {
        if depth > 80 {
            return;
        }
        if self.m.k(i) == "call_expression" {
            let n = self.m.named(i);
            if n.len() >= 2 && self.m.k(n[0]) == "identifier" {
                if let Some(name) = self.m.tok(n[0]) {
                    if self.error_helpers.contains(name) {
                        if let Some(&arg) = self.m.named(n[1]).first() {
                            if let Some(code) = self.m.string_val(arg) {
                                let mut ev = vec![i, n[0], arg];
                                if let Some(hn) = self.m.sym(n[0]) {
                                    ev.push(hn);
                                }
                                if let Some(fid) = self.functions.get(name) {
                                    ev.push(*fid);
                                }
                                if let Some(snode) = self.string_fragment_node(arg) {
                                    ev.push(snode);
                                }
                                ev.sort_unstable();
                                ev.dedup();
                                out.push(json!({
                                    "value": code,
                                    "call_node_id": i,
                                    "callee_node_id": n[0],
                                    "string_node_id": self.string_fragment_node(arg).unwrap_or(arg),
                                    "helper": name,
                                    "evidence": ev,
                                }));
                            }
                        }
                    }
                }
            }
        }
        for j in self.m.named(i) {
            self.collect_error_calls(j, depth + 1, out);
        }
    }

    fn state_initial_fields(&self, out: &mut Vec<Value>) {
        let init_id = self
            .exports
            .iter()
            .find(|(k, _)| k == "initialState")
            .and_then(|(_, f)| self.functions.get(f).copied())
            .or_else(|| self.functions.get("initialState").copied());
        let init_id = match init_id {
            Some(id) => id,
            None => return,
        };
        let n = self.m.named(init_id);
        if n.len() < 3 || self.m.k(n[2]) != "statement_block" {
            return;
        }
        for st in self.m.named(n[2]) {
            if self.m.k(st) != "return_statement" {
                continue;
            }
            let sn = self.m.named(st);
            if sn.is_empty() || self.m.k(sn[0]) != "object" {
                continue;
            }
            for p in self.m.named(sn[0]) {
                let pn = self.m.named(p);
                if pn.len() != 2 || self.m.k(p) != "pair" {
                    continue;
                }
                let field = match self.m.tok(pn[0]) {
                    Some(s) => s.to_owned(),
                    None => continue,
                };
                let value = self.m.unparen(pn[1]);
                let mut summary = json!({"kind": self.m.k(value)});
                if let Some(t) = self.m.tok(value) {
                    summary["token"] = json!(t);
                } else if self.m.k(value) == "new_expression" {
                    let nn = self.m.named(value);
                    if let Some(&ctor) = nn.first() {
                        if let Some(name) = self.m.tok(ctor) {
                            summary["constructor"] = json!(name);
                        }
                    }
                }
                let mut ev = vec![init_id, st, sn[0], p, pn[0], value];
                ev.sort_unstable();
                ev.dedup();
                out.push(json!({
                    "field": field,
                    "node_id": pn[0],
                    "value_node_id": value,
                    "value": summary,
                    "evidence": ev,
                }));
            }
        }
    }

    fn collect_state_writes(&self, i: usize, depth: usize, out: &mut Vec<Value>) {
        if depth > 80 {
            return;
        }
        let k = self.m.k(i);
        if k == "assignment_expression" || k == "augmented_assignment_expression" {
            let n = self.m.named(i);
            if n.len() >= 2 {
                if let Some((base_sym, _, props)) = self.m.expr_path(n[0]) {
                    if base_sym == Some(self.state_param.2) && !props.is_empty() {
                        let target = format!("{}.{}", self.state_role, props.join("."));
                        let lhs = self.m.unparen(n[0]);
                        let value_field = self.field_of_expr(n[1]);
                        let mut ev = vec![i, lhs, n[0], n[1]];
                        ev.sort_unstable();
                        ev.dedup();
                        let mut item = json!({
                            "target": target,
                            "operation": "assign",
                            "kind": "assignment",
                            "node_id": i,
                            "left_node_id": lhs,
                            "value_node_id": n[1],
                            "evidence": ev,
                        });
                        if let Some(f) = value_field {
                            item["value_field"] = json!(f);
                        }
                        if let Some(op) = self.m.op(i) {
                            item["operator"] = json!(op);
                        }
                        out.push(item);
                    }
                }
            }
        } else if k == "call_expression" {
            let n = self.m.named(i);
            if n.len() >= 2 && self.m.k(n[0]) == "member_expression" {
                let callee = self.m.unparen(n[0]);
                if let Some((base_sym, _, props)) = self.m.expr_path(callee) {
                    if base_sym == Some(self.state_param.2) && props.len() >= 2 {
                        let method = props.last().cloned().unwrap_or_default();
                        let mutating = matches!(
                            method.as_str(),
                            "set"
                                | "delete"
                                | "clear"
                                | "add"
                                | "push"
                                | "pop"
                                | "shift"
                                | "unshift"
                                | "splice"
                                | "sort"
                                | "reverse"
                        );
                        if mutating {
                            let receiver_props = &props[..props.len() - 1];
                            let target =
                                format!("{}.{}", self.state_role, receiver_props.join("."));
                            let cn = self.m.named(callee);
                            let receiver_node = cn.first().copied().unwrap_or(i);
                            let prop_node = cn.get(1).copied().unwrap_or(callee);
                            let args: Vec<usize> = self.m.named(n[1]);
                            let arg_fields: Vec<Value> = args
                                .iter()
                                .filter_map(|a| self.field_of_expr(*a))
                                .map(|s| json!(s))
                                .collect();
                            let mut ev = vec![i, callee, receiver_node, prop_node];
                            ev.extend(args.iter().copied());
                            ev.sort_unstable();
                            ev.dedup();
                            out.push(json!({
                                "target": target,
                                "operation": method,
                                "kind": "method_call",
                                "method": method,
                                "method_node_id": prop_node,
                                "receiver_node_id": receiver_node,
                                "node_id": i,
                                "arguments": args,
                                "argument_fields": arg_fields,
                                "evidence": ev,
                            }));
                        }
                    }
                }
            }
        }
        for j in self.m.named(i) {
            self.collect_state_writes(j, depth + 1, out);
        }
    }

    fn derive(mut self) -> R<Value> {
        let root_attrs = &self.m.nodes[0]["attrs"];
        let graph_meta = json!({
            "root_id": 0,
            "schema": root_attrs["schema"],
            "extractor": root_attrs["extractor"],
            "node_count": self.m.nodes.len(),
            "edge_count": self.m.edge_count,
        });

        // ---- guards and raw condition sites --------------------------------
        let mut if_nodes = Vec::new();
        self.collect_ifs(self.reduce_body, &mut if_nodes, 0);
        let mut cmps: Vec<Value> = Vec::new();
        let mut guard_records: Vec<Value> = Vec::new();
        let mut error_call_guard: std::collections::HashMap<usize, usize> =
            std::collections::HashMap::new();

        for (order, &if_id) in if_nodes.iter().enumerate() {
            let cond_id = self.m.field_kid(if_id, "condition").unwrap_or(if_id);
            let cons_id = self.m.field_kid(if_id, "consequence").unwrap_or(if_id);
            let mut checks = Vec::new();
            let mut ev = std::collections::BTreeSet::new();
            self.analyze_condition(cond_id, false, &mut checks, &mut cmps, &mut ev, 0);
            let err = self.consequence_error(cons_id);
            if let Some((_, call_id, _, _, _)) = &err {
                error_call_guard.insert(*call_id, if_id);
            }
            if let Some((ref code, call_id, str_id, ref eev, _)) = err {
                ev.extend(eev.iter().copied());
                ev.extend([if_id, cond_id, cons_id]);
                let mut fields: Vec<String> = checks
                    .iter()
                    .filter_map(|c| c["field"].as_str().map(|s| s.to_owned()))
                    .collect();
                fields.sort();
                fields.dedup();
                let mut evv: Vec<usize> = ev.iter().copied().collect();
                evv.sort_unstable();
                evv.dedup();
                guard_records.push(json!({
                    "order": order,
                    "node_id": if_id,
                    "condition_node_id": cond_id,
                    "consequence_node_id": cons_id,
                    "fields": fields,
                    "checks": checks,
                    "outcome": "error",
                    "error_code": code,
                    "error_call_node_id": call_id,
                    "error_string_node_id": str_id,
                    "evidence": evv,
                }));
            } else {
                let mut fields: Vec<String> = checks
                    .iter()
                    .filter_map(|c| c["field"].as_str().map(|s| s.to_owned()))
                    .collect();
                fields.sort();
                fields.dedup();
                ev.extend([if_id, cond_id, cons_id]);
                let mut evv: Vec<usize> = ev.iter().copied().collect();
                evv.sort_unstable();
                evv.dedup();
                guard_records.push(json!({
                    "order": order,
                    "node_id": if_id,
                    "condition_node_id": cond_id,
                    "consequence_node_id": cons_id,
                    "fields": fields,
                    "checks": checks,
                    "outcome": "branch",
                    "error_code": Value::Null,
                    "error_call_node_id": Value::Null,
                    "error_string_node_id": Value::Null,
                    "evidence": evv,
                }));
            }
        }

        // Operation field: the command field compared with the most string
        // literals.  No protocol spelling is assumed.
        let mut counts: std::collections::BTreeMap<
            String,
            (usize, std::collections::BTreeSet<String>),
        > = std::collections::BTreeMap::new();
        for c in &cmps {
            if let (Some(f), Some(v)) = (c["field"].as_str(), c["value"].as_str()) {
                let e = counts.entry(f.to_owned()).or_default();
                e.0 += 1;
                e.1.insert(v.to_owned());
            }
        }
        let op_field = counts
            .iter()
            .max_by_key(|(_, (n, vals))| (*n, vals.len()))
            .map(|(f, _)| f.clone())
            .ok_or("no command literal comparisons")?;

        // ---- helpers referenced by guards ----------------------------------
        let mut helper_names: Vec<String> = Vec::new();
        for g in &guard_records {
            if let Some(checks) = g["checks"].as_array() {
                for c in checks {
                    if c["kind"] == "helper_call" {
                        if let Some(n) = c["function"].as_str() {
                            if self.functions.contains_key(n)
                                && !helper_names.iter().any(|x| x == n)
                            {
                                helper_names.push(n.to_owned());
                            }
                        }
                    }
                }
            }
        }
        helper_names.sort();
        let mut helpers: std::collections::BTreeMap<String, HelperFact> =
            std::collections::BTreeMap::new();
        for name in &helper_names {
            if let Some(&fid) = self.functions.get(name) {
                let fact = self.analyze_helper(name, fid)?;
                helpers.insert(name.clone(), fact);
            }
        }

        // ---- enforced operations & rejection -------------------------------
        let mut allowed: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut dispatch_eq: Vec<Value> = Vec::new();
        let mut allowlists: Vec<Value> = Vec::new();
        for g in &guard_records {
            let checks = g["checks"].as_array().cloned().unwrap_or_default();
            let op_checks: Vec<&Value> = checks
                .iter()
                .filter(|c| c["kind"] == "literal_compare" && c["field"] == op_field.as_str())
                .collect();
            let all_op_neq = !op_checks.is_empty()
                && op_checks.len() == checks.len()
                && op_checks
                    .iter()
                    .all(|c| c["operator"] == "!==" || c["operator"] == "!=");
            if all_op_neq {
                let vals: Vec<String> = op_checks
                    .iter()
                    .filter_map(|c| c["value"].as_str().map(|s| s.to_owned()))
                    .collect();
                for v in &vals {
                    allowed.insert(v.clone());
                }
                allowlists.push(json!({
                    "values": vals,
                    "guard_node_id": g["node_id"],
                    "error_code": g["error_code"],
                    "condition_node_id": g["condition_node_id"],
                    "evidence": g["evidence"],
                }));
            }
            for c in op_checks {
                if c["operator"] == "===" || c["operator"] == "==" {
                    if let Some(v) = c["value"].as_str() {
                        allowed.insert(v.to_owned());
                        dispatch_eq.push(json!({
                            "value": v,
                            "guard_node_id": g["node_id"],
                            "outcome": g["outcome"],
                            "error_code": g["error_code"],
                            "node_id": c["node_id"],
                            "evidence": c["evidence"],
                        }));
                    }
                }
            }
        }
        let rejection = guard_records
            .iter()
            .find(|g| {
                let checks = g["checks"].as_array().cloned().unwrap_or_default();
                !checks.is_empty()
                    && checks.len()
                        == checks
                            .iter()
                            .filter(|c| {
                                c["kind"] == "literal_compare"
                                    && c["field"] == op_field.as_str()
                                    && (c["operator"] == "!==" || c["operator"] == "!=")
                            })
                            .count()
            })
            .map(|g| {
                json!({
                    "error_code": g["error_code"],
                    "guard_node_id": g["node_id"],
                    "condition_node_id": g["condition_node_id"],
                    "evidence": g["evidence"],
                })
            })
            .unwrap_or(Value::Null);

        // ---- per-field constraints -----------------------------------------
        #[derive(Default)]
        struct FieldRule {
            type_name: Option<String>,
            pattern: Option<String>,
            regex_node: Option<usize>,
            regex_pattern_node: Option<usize>,
            regex_constant: Option<String>,
            regex_constant_node: Option<usize>,
            min: Option<i64>,
            max: Option<i64>,
            min_constant: Option<String>,
            max_constant: Option<String>,
            min_node: Option<usize>,
            max_node: Option<usize>,
            builtin: Option<String>,
            helper: Option<String>,
            helper_function_id: Option<usize>,
            error_code: Option<String>,
            guard_node_id: Option<usize>,
            evidence: std::collections::BTreeSet<usize>,
        }
        let mut field_rules: std::collections::BTreeMap<String, FieldRule> =
            std::collections::BTreeMap::new();
        let mut command_shape: Option<Value> = None;
        let mut sequence_rule: Option<Value> = None;

        for g in &guard_records {
            let checks = g["checks"].as_array().cloned().unwrap_or_default();
            let g_ev = g["evidence"].as_array().cloned().unwrap_or_default();
            for c in &checks {
                let field = match c["field"].as_str() {
                    Some(f) => f,
                    None => continue,
                };
                if field == "$command" {
                    let kind = c["kind"].as_str().unwrap_or("");
                    let check = c["check"].as_str().unwrap_or("");
                    if kind == "shape" || kind == "array_rejection" || kind == "field_type" {
                        let entry = command_shape.get_or_insert_with(|| {
                            json!({
                                "subject": "command",
                                "must_be": "non-null object",
                                "reject_array": false,
                                "checks": [],
                                "guard_node_id": g["node_id"],
                                "error_code": g["error_code"],
                                "evidence": [],
                            })
                        });
                        if let Some(arr) = entry["checks"].as_array_mut() {
                            arr.push(c.clone());
                        }
                        if kind == "array_rejection" {
                            entry["reject_array"] = json!(true);
                        }
                        if check == "non_null" {
                            entry["non_null"] = json!(true);
                        }
                        if kind == "field_type" {
                            entry["must_be"] = json!(format!(
                                "non-null object (typeof {})",
                                c["value"].as_str().unwrap_or("object")
                            ));
                        }
                        let mut ev: Vec<usize> = g_ev
                            .iter()
                            .filter_map(|v| v.as_u64().map(|x| x as usize))
                            .collect();
                        ev.sort_unstable();
                        ev.dedup();
                        entry["evidence"] = json!(ev);
                    }
                    continue;
                }
                let ckind = c["kind"].as_str().unwrap_or("");
                if !matches!(
                    ckind,
                    "field_type" | "helper_call" | "safe_integer_builtin" | "literal_compare"
                ) {
                    continue;
                }
                let rule = field_rules.entry(field.to_owned()).or_default();
                if let Some(code) = g["error_code"].as_str() {
                    if rule.error_code.is_none() {
                        rule.error_code = Some(code.to_owned());
                        rule.guard_node_id = g["node_id"].as_u64().map(|v| v as usize);
                    }
                }
                if let Some(evs) = c["evidence"].as_array() {
                    rule.evidence
                        .extend(evs.iter().filter_map(|v| v.as_u64().map(|x| x as usize)));
                }
                rule.evidence
                    .extend(g_ev.iter().filter_map(|v| v.as_u64().map(|x| x as usize)));
                match ckind {
                    "field_type" => {
                        let op = c["operator"].as_str().unwrap_or("");
                        if op == "!==" || op == "!=" {
                            if let Some(v) = c["value"].as_str() {
                                rule.type_name = Some(v.to_owned());
                            }
                        }
                    }
                    "helper_call" => {
                        if let Some(fname) = c["function"].as_str() {
                            if let Some(h) = helpers.get(fname) {
                                rule.helper = Some(fname.to_owned());
                                rule.helper_function_id = Some(h.function_id);
                                if let Some(t) = &h.type_name {
                                    rule.type_name = Some(t.clone());
                                }
                                if let Some(p) = &h.pattern {
                                    rule.pattern = Some(p.clone());
                                    rule.regex_node = h.regex_node;
                                    rule.regex_pattern_node = h.regex_pattern_node;
                                    rule.regex_constant = h.regex_constant.clone();
                                    rule.regex_constant_node = h.regex_constant_node;
                                }
                                if let Some(v) = h.min {
                                    rule.min = Some(v);
                                    rule.min_constant = h.min_constant.clone();
                                    rule.min_node = h.min_node;
                                }
                                if let Some(v) = h.max {
                                    rule.max = Some(v);
                                    rule.max_constant = h.max_constant.clone();
                                    rule.max_node = h.max_node;
                                }
                                if let Some(b) = &h.builtin {
                                    rule.builtin = Some(b.clone());
                                }
                                rule.evidence.extend(h.evidence.iter().copied());
                            }
                        }
                    }
                    "safe_integer_builtin" => {
                        rule.builtin = c["call"].as_str().map(|s| s.to_owned());
                        if rule.type_name.is_none() {
                            rule.type_name = Some("number".into());
                        }
                    }
                    _ => {}
                }
            }
            // State counter sequence rule from guard with error.
            if let Some(code) = g["error_code"].as_str() {
                for c in &checks {
                    if c["kind"] == "counter_sequence" {
                        let mut ev: Vec<usize> = g_ev
                            .iter()
                            .filter_map(|v| v.as_u64().map(|x| x as usize))
                            .collect();
                        if let Some(cev) = c["evidence"].as_array() {
                            ev.extend(cev.iter().filter_map(|v| v.as_u64().map(|x| x as usize)));
                        }
                        ev.sort_unstable();
                        ev.dedup();
                        sequence_rule = Some(json!({
                            "field": c["field"],
                            "counter_path": c["counter_path"],
                            "step": c["step"],
                            "operator": c["operator"],
                            "error_code": code,
                            "guard_node_id": g["node_id"],
                            "condition_node_id": g["condition_node_id"],
                            "evidence": ev,
                        }));
                    }
                }
            }
        }

        let mut field_constraints = serde_json::Map::new();
        let mut key_pattern: Option<Value> = None;
        let mut safe_fields: Vec<Value> = Vec::new();
        let mut safe_ev: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
        let mut safe_min: Option<i64> = None;
        let mut safe_max: Option<i64> = None;
        let mut safe_min_constant: Option<String> = None;
        let mut safe_max_constant: Option<String> = None;

        for (field, r) in &field_rules {
            let ev: Vec<usize> = r.evidence.iter().copied().collect();
            let mut item = json!({
                "field": field,
                "type": r.type_name,
                "pattern": r.pattern,
                "min": r.min,
                "max": r.max,
                "helper": r.helper,
                "helper_function_id": r.helper_function_id,
                "error_code": r.error_code,
                "guard_node_id": r.guard_node_id,
                "evidence": ev,
            });
            if let Some(v) = &r.regex_constant {
                item["regex_constant"] = json!(v);
            }
            if let Some(v) = r.regex_constant_node {
                item["regex_constant_node_id"] = json!(v);
            }
            if let Some(v) = r.regex_node {
                item["regex_node_id"] = json!(v);
            }
            if let Some(v) = r.regex_pattern_node {
                item["regex_pattern_node_id"] = json!(v);
            }
            if let Some(v) = &r.builtin {
                item["builtin"] = json!(v);
            }
            if let Some(v) = &r.min_constant {
                item["min_constant"] = json!(v);
            }
            if let Some(v) = &r.max_constant {
                item["max_constant"] = json!(v);
            }
            if let Some(v) = r.min_node {
                item["min_node_id"] = json!(v);
            }
            if let Some(v) = r.max_node {
                item["max_node_id"] = json!(v);
            }
            field_constraints.insert(field.clone(), item);

            if let Some(p) = &r.pattern {
                if key_pattern.is_none() {
                    key_pattern = Some(json!({
                        "field": field,
                        "type": r.type_name,
                        "pattern": p,
                        "regex_node_id": r.regex_node,
                        "regex_pattern_node_id": r.regex_pattern_node,
                        "regex_constant": r.regex_constant,
                        "regex_constant_node_id": r.regex_constant_node,
                        "helper": r.helper,
                        "helper_function_id": r.helper_function_id,
                        "guard_node_id": r.guard_node_id,
                        "error_code": r.error_code,
                        "evidence": ev,
                    }));
                }
            }
            let is_safe = r
                .builtin
                .as_deref()
                .map(|b| b.contains("SafeInteger"))
                .unwrap_or(false)
                || (r.type_name.as_deref() == Some("number")
                    && (r.min.is_some() || r.max.is_some()));
            if is_safe {
                safe_ev.extend(r.evidence.iter().copied());
                if safe_min.is_none() {
                    safe_min = r.min;
                    safe_min_constant = r.min_constant.clone();
                }
                if safe_max.is_none() {
                    safe_max = r.max;
                    safe_max_constant = r.max_constant.clone();
                }
                let mut entry = json!({
                    "field": field,
                    "type": r.type_name,
                    "min": r.min,
                    "max": r.max,
                    "builtin": r.builtin,
                    "helper": r.helper,
                    "helper_function_id": r.helper_function_id,
                    "error_code": r.error_code,
                    "guard_node_id": r.guard_node_id,
                    "evidence": ev,
                });
                if let Some(v) = &r.min_constant {
                    entry["min_constant"] = json!(v);
                }
                if let Some(v) = &r.max_constant {
                    entry["max_constant"] = json!(v);
                }
                if let Some(v) = r.min_node {
                    entry["min_node_id"] = json!(v);
                }
                if let Some(v) = r.max_node {
                    entry["max_node_id"] = json!(v);
                }
                safe_fields.push(entry);
            }
        }
        let helpers_json: Vec<Value> = helpers.values().map(|h| h.to_value()).collect();

        // ---- observations ---------------------------------------------------
        let mut command_accesses = Vec::new();
        self.collect_command_accesses(&mut command_accesses, 0);
        let mut command_fields_map: std::collections::BTreeMap<String, Vec<Value>> =
            std::collections::BTreeMap::new();
        for a in &command_accesses {
            if let Some(f) = a["field"].as_str() {
                command_fields_map
                    .entry(f.to_owned())
                    .or_default()
                    .push(a.clone());
            }
        }
        let mut command_fields: Vec<Value> = Vec::new();
        for (field, accesses) in &command_fields_map {
            let mut ev = std::collections::BTreeSet::new();
            for a in accesses {
                if let Some(ids) = a["evidence"].as_array() {
                    ev.extend(ids.iter().filter_map(|v| v.as_u64().map(|x| x as usize)));
                }
            }
            let evv: Vec<usize> = ev.into_iter().collect();
            command_fields.push(json!({
                "field": field,
                "accesses": accesses,
                "evidence": evv,
            }));
        }

        let mut reply_objects = Vec::new();
        let mut roots = vec![self.reduce_body];
        for (fname, &fid) in &self.functions {
            if self.error_helpers.contains(fname) {
                let n = self.m.named(fid);
                if n.len() >= 3 {
                    roots.push(n[2]);
                }
            }
        }
        self.collect_reply_objects(&roots, &mut reply_objects);
        let mut result_types: Vec<Value> = Vec::new();
        let mut result_type_index: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for obj in &reply_objects {
            if let Some(t) = obj["type"].as_str() {
                let idx = match result_type_index.get(t) {
                    Some(&i) => i,
                    None => {
                        let i = result_types.len();
                        result_types.push(json!({
                            "value": t,
                            "object_ids": [],
                            "ops": [],
                            "evidence": [],
                        }));
                        result_type_index.insert(t.to_owned(), i);
                        i
                    }
                };
                let entry = &mut result_types[idx];
                let oid = obj["object_node_id"].as_u64().unwrap_or(0) as usize;
                if let Some(a) = entry["object_ids"].as_array_mut() {
                    a.push(json!(oid));
                }
                if let Some(op) = obj["op"].as_str() {
                    if let Some(a) = entry["ops"].as_array_mut() {
                        if !a.iter().any(|v| v.as_str() == Some(op)) {
                            a.push(json!(op));
                        }
                    }
                }
                if let Some(ids) = obj["evidence"].as_array() {
                    if let Some(a) = entry["evidence"].as_array_mut() {
                        for v in ids {
                            if !a.contains(v) {
                                a.push(v.clone());
                            }
                        }
                    }
                }
            }
        }
        for entry in &mut result_types {
            if let Some(a) = entry["object_ids"].as_array_mut() {
                let mut nums: Vec<u64> = a.iter().filter_map(|v| v.as_u64()).collect();
                nums.sort_unstable();
                nums.dedup();
                *a = nums.into_iter().map(|v| json!(v)).collect();
            }
            if let Some(a) = entry["evidence"].as_array_mut() {
                let mut nums: Vec<u64> = a.iter().filter_map(|v| v.as_u64()).collect();
                nums.sort_unstable();
                nums.dedup();
                *a = nums.into_iter().map(|v| json!(v)).collect();
            }
        }

        let mut error_calls = Vec::new();
        self.collect_error_calls(self.reduce_body, 0, &mut error_calls);
        for c in &mut error_calls {
            if let Some(call_id) = c["call_node_id"].as_u64() {
                if let Some(&gid) = error_call_guard.get(&(call_id as usize)) {
                    c["guard_node_id"] = json!(gid);
                }
            }
        }
        let mut error_codes: Vec<Value> = Vec::new();
        let mut error_code_index: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for c in &error_calls {
            if let Some(code) = c["value"].as_str() {
                let idx = match error_code_index.get(code) {
                    Some(&i) => i,
                    None => {
                        let i = error_codes.len();
                        error_codes.push(json!({
                            "value": code,
                            "occurrences": [],
                            "evidence": [],
                        }));
                        error_code_index.insert(code.to_owned(), i);
                        i
                    }
                };
                let entry = &mut error_codes[idx];
                if let Some(a) = entry["occurrences"].as_array_mut() {
                    a.push(c.clone());
                }
                if let Some(ids) = c["evidence"].as_array() {
                    if let Some(a) = entry["evidence"].as_array_mut() {
                        for v in ids {
                            if !a.contains(v) {
                                a.push(v.clone());
                            }
                        }
                    }
                }
            }
        }
        for entry in &mut error_codes {
            if let Some(a) = entry["evidence"].as_array_mut() {
                let mut nums: Vec<u64> = a.iter().filter_map(|v| v.as_u64()).collect();
                nums.sort_unstable();
                nums.dedup();
                *a = nums.into_iter().map(|v| json!(v)).collect();
            }
        }

        let mut state_writes = Vec::new();
        self.collect_state_writes(self.reduce_body, 0, &mut state_writes);
        let mut state_initial = Vec::new();
        self.state_initial_fields(&mut state_initial);

        let mut write_targets: std::collections::BTreeMap<String, WriteEvidence> =
            std::collections::BTreeMap::new();
        for w in &state_writes {
            if let Some(target) = w["target"].as_str() {
                let e = write_targets.entry(target.to_owned()).or_default();
                if let Some(op) = w["operation"].as_str() {
                    e.0.insert(op.to_owned());
                }
                if let Some(ids) = w["evidence"].as_array() {
                    e.1.extend(ids.iter().filter_map(|v| v.as_u64().map(|x| x as usize)));
                }
                e.2.push(w.clone());
            }
        }
        let write_target_list: Vec<Value> = write_targets
            .iter()
            .map(|(target, (ops, ev, sites))| {
                json!({
                    "target": target,
                    "operations": ops.iter().cloned().collect::<Vec<_>>(),
                    "sites": sites.len(),
                    "evidence": ev.iter().copied().collect::<Vec<_>>(),
                })
            })
            .collect();

        let validation_order: Vec<Value> = guard_records
            .iter()
            .filter(|g| g["outcome"] == "error")
            .enumerate()
            .map(|(i, g)| {
                json!({
                    "step": i,
                    "guard_node_id": g["node_id"],
                    "condition_node_id": g["condition_node_id"],
                    "fields": g["fields"],
                    "checks": g["checks"],
                    "error_code": g["error_code"],
                    "evidence": g["evidence"],
                })
            })
            .collect();

        let target = json!({
            "function": "reduce",
            "function_id": self.reduce_id,
            "exports": self.exports.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
            "state_parameter": {
                "role": "state",
                "name": self.state_param.0,
                "node_id": self.state_param.1,
                "symbol": self.state_param.2,
            },
            "command_parameter": {
                "role": "command",
                "name": self.command_param.0,
                "node_id": self.command_param.1,
                "symbol": self.command_param.2,
            },
        });

        let mut op_values: Vec<String> = Vec::new();
        for c in cmps
            .iter()
            .filter(|c| c["field"].as_str() == Some(op_field.as_str()))
        {
            if let Some(v) = c["value"].as_str() {
                if !op_values.iter().any(|x| x == v) {
                    op_values.push(v.to_owned());
                }
            }
        }
        let command_field_names: Vec<String> = command_fields_map.keys().cloned().collect();
        let result_type_values: Vec<String> = result_types
            .iter()
            .filter_map(|v| v["value"].as_str().map(|s| s.to_owned()))
            .collect();
        let error_code_values: Vec<String> = error_codes
            .iter()
            .filter_map(|v| v["value"].as_str().map(|s| s.to_owned()))
            .collect();
        let state_write_target_value: Vec<String> = write_targets.keys().cloned().collect();

        let observations = json!({
            "op_literals": cmps.iter().filter(|c| {
                c["field"].as_str() == Some(op_field.as_str())
            }).cloned().collect::<Vec<_>>(),
            "op_literal_values": op_values,
            "command_field_names": command_field_names,
            "result_type_values": result_type_values,
            "error_code_values": error_code_values,
            "state_write_targets": state_write_target_value,
            "literal_comparisons": cmps,
            "command_fields": command_fields,
            "result_types": result_types,
            "reply_objects": reply_objects,
            "error_codes": error_codes,
            "error_call_sites": error_calls,
            "state_writes": state_writes,
            "state_initial_fields": state_initial,
            "helper_functions": helpers_json,
        });

        let safe_json = json!({
            "fields": safe_fields,
            "min": safe_min,
            "max": safe_max,
            "min_constant": safe_min_constant,
            "max_constant": safe_max_constant,
            "evidence": safe_ev.iter().copied().collect::<Vec<_>>(),
        });

        let constraints = json!({
            "operation_field": op_field,
            "operations": {
                "allowed": allowed.iter().cloned().collect::<Vec<_>>(),
                "rejection": rejection,
                "allowlists": allowlists,
                "dispatch_equalities": dispatch_eq,
            },
            "command_shape": command_shape,
            "key_pattern": key_pattern,
            "safe_integer": safe_json,
            "field_constraints": field_constraints,
            "guards": guard_records,
            "validation_order": validation_order,
            "state": {
                "initial_fields": state_initial,
                "write_targets": write_target_list,
                "sequence_rule": sequence_rule,
            },
            "helpers": helpers_json,
        });

        Ok(json!({
            "schema": "ozma.state-contract/1",
            "graph": graph_meta,
            "target": target,
            "observations": observations,
            "constraints": constraints,
        }))
    }
}

/// Derive protocol facts and evidence from a `js_graph.aperture_input` graph.
///
/// The returned document separates raw `observations` (literal sites and
/// syntactic references) from `constraints` (rules tied to rejecting guards).
/// All extracted protocol values come from graph nodes; malformed or
/// unrecognisable graph shapes return `Err` rather than guessed facts.
pub fn derive(graph: &serde_json::Value) -> Result<serde_json::Value, String> {
    let analyzer = Analyzer::new(graph)?;
    analyzer.derive()
}
