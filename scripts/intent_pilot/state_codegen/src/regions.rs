//! Reviewed composition of independent graph regions. Each region has a
//! canonical signature independent of source positions, node ids and local
//! binding numbers. Only reviewed response labels are canonicalized as
//! parameters; all guards, operators, numbers and control flow remain pinned.
use crate::{Graph, R};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
struct Marks {
    label_strings: BTreeSet<usize>,
    response_keys: BTreeSet<usize>,
}

struct CanonContext<'a> {
    bindings: &'a BTreeMap<usize, usize>,
    marks: &'a Marks,
}

fn put(h: &mut Sha256, bytes: &[u8]) {
    h.update((bytes.len() as u64).to_be_bytes());
    h.update(bytes);
}

fn put_str(h: &mut Sha256, text: &str) {
    put(h, text.as_bytes());
}

fn is_bigint(tok: &str) -> bool {
    tok.strip_prefix("0x")
        .and_then(|s| s.strip_suffix('n'))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl Graph<'_> {
    fn canonical_node(&self, h: &mut Sha256, node: usize, ctx: &CanonContext<'_>) -> R<()> {
        let attrs = &self.nodes[node]["attrs"];
        put_str(h, self.k(node));
        put_str(h, if attrs["named"] == true { "1" } else { "0" });
        put_str(h, attrs["field"].as_str().ok_or("region field")?);

        match self.k(node) {
            "identifier" => {
                if let Some(sym) = attrs["symbol"].as_u64() {
                    let sym = sym as usize;
                    let binding = ctx
                        .bindings
                        .get(&sym)
                        .ok_or_else(|| format!("unresolved region binding {sym}"))?;
                    put_str(
                        h,
                        if attrs["private"] == true {
                            "decl"
                        } else {
                            "ref"
                        },
                    );
                    put_str(h, &binding.to_string());
                } else {
                    put_str(h, "global");
                    put_str(h, self.tok(node)?);
                }
            }
            "number" if is_bigint(self.tok(node)?) => put_str(h, "bigint_param"),
            "string_fragment" if ctx.marks.label_strings.contains(&node) => {
                put_str(h, "label_param");
            }
            "property_identifier" if ctx.marks.response_keys.contains(&node) => {
                put_str(h, "key_param");
            }
            _ => match attrs.get("token").and_then(|v| v.as_str()) {
                Some(token) => {
                    put_str(h, "token");
                    put_str(h, token);
                }
                None => put_str(h, "no_token"),
            },
        }

        put_str(h, &self.kids[node].len().to_string());
        for &child in &self.kids[node] {
            self.canonical_node(h, child, ctx)?;
        }
        Ok(())
    }

    fn region_digest(
        &self,
        node: usize,
        bindings: &BTreeMap<usize, usize>,
        marks: &Marks,
    ) -> R<String> {
        let mut h = Sha256::new();
        put_str(&mut h, "region");
        self.canonical_node(&mut h, node, &CanonContext { bindings, marks })?;
        Ok(format!("{:x}", h.finalize()))
    }

    fn header_digest(
        &self,
        function: usize,
        body: usize,
        bindings: &BTreeMap<usize, usize>,
        marks: &Marks,
    ) -> R<String> {
        let mut h = Sha256::new();
        put_str(&mut h, "header");
        let ctx = CanonContext { bindings, marks };
        for &child in &self.kids[function] {
            if child == body {
                put_str(&mut h, "body");
            } else {
                self.canonical_node(&mut h, child, &ctx)?;
            }
        }
        Ok(format!("{:x}", h.finalize()))
    }

    fn function_bindings(&self, function: usize) -> R<BTreeMap<usize, usize>> {
        fn walk(
            graph: &Graph<'_>,
            node: usize,
            bindings: &mut BTreeMap<usize, usize>,
            next: &mut usize,
        ) {
            let attrs = &graph.nodes[node]["attrs"];
            if let Some(sym) = attrs["symbol"].as_u64() {
                let sym = sym as usize;
                if attrs["private"] == true && sym == node && !bindings.contains_key(&sym) {
                    bindings.insert(sym, *next);
                    *next += 1;
                }
            }
            for &child in &graph.kids[node] {
                walk(graph, child, bindings, next);
            }
        }
        let mut bindings = BTreeMap::new();
        let mut next = 0;
        walk(self, function, &mut bindings, &mut next);
        Ok(bindings)
    }

    fn mark_strings(&self, node: usize, marks: &mut Marks) {
        if self.k(node) == "string_fragment" {
            marks.label_strings.insert(node);
        }
        for &child in &self.kids[node] {
            self.mark_strings(child, marks);
        }
    }

    fn mark_response_object(&self, object: usize, marks: &mut Marks) -> R<()> {
        if self.k(object) != "object" {
            return Ok(());
        }
        for pair in self.named(object) {
            if self.k(pair) != "pair" {
                continue;
            }
            let [key, value] = self.parts(pair)?;
            if self.k(key) == "property_identifier" {
                marks.response_keys.insert(key);
            }
            self.mark_strings(value, marks);
        }
        Ok(())
    }

    fn collect_marks(&self, function: usize, name: &str) -> R<Marks> {
        let mut marks = Marks::default();
        let mut pending = vec![function];
        while let Some(node) = pending.pop() {
            match self.k(node) {
                "call_expression" => {
                    let [callee, args] = self.parts(node)?;
                    if self.k(callee) == "identifier" && self.tok(callee).ok() == Some("errorReply")
                    {
                        for arg in self.named(args) {
                            if self.k(arg) == "string" {
                                self.mark_strings(arg, &mut marks);
                            }
                        }
                    }
                    if self.k(callee) == "member_expression" {
                        let [_, property] = self.parts(callee)?;
                        if self.k(property) == "property_identifier"
                            && self.tok(property).ok() == Some("push")
                        {
                            for arg in self.named(args) {
                                if self.k(arg) == "object" {
                                    self.mark_response_object(arg, &mut marks)?;
                                }
                            }
                        }
                    }
                }
                "return_statement" => {
                    let [value] = self.parts(node)?;
                    if name == "errorReply" && self.k(value) == "object" {
                        self.mark_response_object(value, &mut marks)?;
                    }
                    if name == "reduce" && self.k(value) == "object" {
                        for pair in self.named(value) {
                            if self.k(pair) != "pair" {
                                continue;
                            }
                            let [key, reply] = self.parts(pair)?;
                            if self.k(key) == "property_identifier"
                                && self.tok(key).ok() == Some("reply")
                                && self.k(reply) == "object"
                            {
                                self.mark_response_object(reply, &mut marks)?;
                            }
                        }
                    }
                }
                _ => {}
            }
            for child in self.named(node).into_iter().rev() {
                pending.push(child);
            }
        }
        Ok(marks)
    }

    fn external_refs(&self, function: usize) -> R<BTreeSet<String>> {
        let [name, _, _] = self.parts(function)?;
        let mut refs = BTreeSet::new();
        let mut pending = vec![function];
        while let Some(node) = pending.pop() {
            if node != name
                && self.k(node) == "identifier"
                && self.nodes[node]["attrs"]["symbol"].as_u64().is_none()
            {
                refs.insert(self.tok(node)?.to_owned());
            }
            pending.extend(self.named(node));
        }
        Ok(refs)
    }

    fn subtree_contains(&self, root: usize, target: usize) -> bool {
        let mut pending = vec![root];
        while let Some(node) = pending.pop() {
            if node == target {
                return true;
            }
            pending.extend(self.kids[node].iter().copied());
        }
        false
    }

    fn validate_directive(&self, node: usize) -> R<()> {
        let [expr] = self.parts(node)?;
        if self.k(node) != "expression_statement"
            || self.k(expr) != "string"
            || self.text(expr)? != "use strict"
        {
            return Err("unreviewed directive region".into());
        }
        Ok(())
    }

    fn validate_exports(&self, node: usize) -> R<()> {
        let [assignment] = self.parts(node)?;
        if self.k(node) != "expression_statement" || self.k(assignment) != "assignment_expression" {
            return Err("unreviewed exports region".into());
        }
        let [left, right] = self.parts(assignment)?;
        let [module, exports] = self.parts(left)?;
        if self.k(left) != "member_expression"
            || self.k(module) != "identifier"
            || self.tok(module)? != "module"
            || self.k(exports) != "property_identifier"
            || self.tok(exports)? != "exports"
            || self.k(right) != "object"
        {
            return Err("unreviewed exports target".into());
        }
        let expected = [
            ("reduce", "reduce"),
            ("initialState", "initialState"),
            ("checksumOf", "checksumOf"),
        ];
        let pairs = self.named(right);
        if pairs.len() != expected.len() {
            return Err("unreviewed exports members".into());
        }
        for (pair, (key_name, value_name)) in pairs.into_iter().zip(expected) {
            let [key, value] = self.parts(pair)?;
            if self.k(pair) != "pair"
                || self.k(key) != "property_identifier"
                || self.tok(key)? != key_name
                || self.k(value) != "identifier"
                || self.nodes[value]["attrs"]["symbol"].as_u64().is_some()
                || self.tok(value).ok() != Some(value_name)
            {
                return Err("unreviewed export binding".into());
            }
        }
        Ok(())
    }

    pub(super) fn validate_reviewed_regions(&self) -> R<Vec<u64>> {
        let items = self.named(0);
        if items.len() < 2 {
            return Err("unreviewed module regions".into());
        }
        self.validate_directive(items[0])?;
        self.validate_exports(*items.last().ok_or("missing exports")?)?;

        let mut globals = BTreeMap::new();
        let mut functions = BTreeMap::new();
        for &item in &items[1..items.len() - 1] {
            match self.k(item) {
                "variable_declaration" => {
                    let [decl] = self.parts(item)?;
                    let [name, _] = self.parts(decl)?;
                    let name = self.tok(name)?.to_owned();
                    if globals.insert(name.clone(), item).is_some() {
                        return Err(format!("duplicate global region {name}"));
                    }
                }
                "function_declaration" => {
                    let [name, _, _] = self.parts(item)?;
                    let name = self.tok(name)?.to_owned();
                    if functions.insert(name.clone(), item).is_some() {
                        return Err(format!("duplicate function region {name}"));
                    }
                }
                _ => return Err("unreviewed top-level statement region".into()),
            }
        }

        if globals.len() != GLOBAL_REGIONS.len() {
            return Err("unreviewed global region set".into());
        }
        for &(role, signature) in GLOBAL_REGIONS {
            let node = *globals.get(role).ok_or("missing global region")?;
            let bindings = BTreeMap::new();
            let marks = Marks::default();
            let actual = self.region_digest(node, &bindings, &marks)?;
            if actual != signature {
                return Err(format!("unreviewed global region {role} {actual}"));
            }
        }

        let expected_functions = HELPER_REGIONS.len() + 1;
        if functions.len() != expected_functions {
            return Err("unreviewed function region set".into());
        }
        for &(role, signature) in HELPER_REGIONS {
            let node = *functions.get(role).ok_or("missing helper region")?;
            let bindings = self.function_bindings(node)?;
            let marks = self.collect_marks(node, role)?;
            let actual = self.region_digest(node, &bindings, &marks)?;
            if actual != signature {
                return Err(format!("unreviewed function region {role} {actual}"));
            }
            let refs = self.external_refs(node)?;
            let expected: BTreeSet<&str> = expected_refs(role).iter().copied().collect();
            if refs.iter().map(String::as_str).collect::<BTreeSet<_>>() != expected {
                return Err(format!("unreviewed cross-region references in {role}"));
            }
        }

        let reduce = *functions.get("reduce").ok_or("missing reduce region")?;
        let [_, params, body] = self.parts(reduce)?;
        if self.k(params) != "formal_parameters" || self.k(body) != "statement_block" {
            return Err("unreviewed reduce header".into());
        }
        let bindings = self.function_bindings(reduce)?;
        let marks = self.collect_marks(reduce, "reduce")?;
        let header = self.header_digest(reduce, body, &bindings, &marks)?;
        if header != REDUCE_HEADER {
            return Err(format!("unreviewed reduce header {header}"));
        }
        let statements = self.named(body);
        if statements.len() != REDUCE_REGIONS.len() {
            return Err("unreviewed reduce region count".into());
        }
        for (position, (&statement, &(role, signature))) in
            statements.iter().zip(REDUCE_REGIONS).enumerate()
        {
            let actual = self.region_digest(statement, &bindings, &marks)?;
            if actual != signature {
                return Err(format!(
                    "unreviewed reduce region {position}:{role} {actual}"
                ));
            }
        }
        let refs = self.external_refs(reduce)?;
        let expected: BTreeSet<&str> = expected_refs("reduce").iter().copied().collect();
        if refs.iter().map(String::as_str).collect::<BTreeSet<_>>() != expected {
            return Err("unreviewed cross-region references in reduce".into());
        }

        let inferred = self.inferred.as_ref().ok_or("inference required")?;
        let evidence = &inferred["evidence"]["graph"];
        let param_symbols = self.params(params)?;
        if param_symbols.len() != 2 {
            return Err("reduce parameters".into());
        }
        let matching = evidence["reduce_function_id"].as_u64() == Some(reduce as u64)
            && evidence["reduce_body_id"].as_u64() == Some(body as u64)
            && evidence["state_symbol"].as_u64() == Some(param_symbols[0] as u64)
            && evidence["command_symbol"].as_u64() == Some(param_symbols[1] as u64);
        if !matching {
            return Err("inference region mismatch".into());
        }
        let increments = inferred["increments"]
            .as_array()
            .ok_or("missing increment evidence")?;
        if increments.is_empty()
            || increments.iter().any(|id| {
                id.as_u64()
                    .is_none_or(|id| !self.subtree_contains(body, id as usize))
            })
        {
            return Err("increment effect outside reduce".into());
        }
        let rows = inferred["rows"].as_array().ok_or("missing row evidence")?;
        if rows.is_empty()
            || rows.iter().any(|id| {
                id.as_u64()
                    .is_none_or(|id| !self.subtree_contains(body, id as usize))
            })
        {
            return Err("row effect outside reduce".into());
        }

        let checksum = *functions.get("checksumOf").ok_or("missing checksum")?;
        let mut constants = Vec::new();
        for node in 0..self.nodes.len() {
            if self.k(node) == "number" && self.tok(node)?.ends_with('n') {
                if !self.subtree_contains(checksum, node) {
                    return Err("BigInt outside checksum".into());
                }
                let token = self.tok(node)?;
                let digits = token
                    .strip_prefix("0x")
                    .and_then(|s| s.strip_suffix('n'))
                    .ok_or("hex BigInt")?;
                constants.push(u64::from_str_radix(digits, 16).map_err(|_| "BigInt range")?);
            }
        }
        if constants.len() != 3 {
            return Err("checksum parameters".into());
        }
        Ok(constants)
    }
}

fn expected_refs(role: &str) -> &'static [&'static str] {
    match role {
        "initialState" => &["Map"],
        "errorReply" => &[],
        "isKey" => &["KEY_PATTERN"],
        "isSafeInteger" => &["Number", "SAFE_MAX", "SAFE_MIN"],
        "checksumOf" => &["BigInt"],
        "reduce" => &[
            "Array",
            "checksumOf",
            "errorReply",
            "isKey",
            "isSafeInteger",
        ],
        _ => &[],
    }
}

const GLOBAL_REGIONS: &[(&str, &str)] = &[
    (
        "KEY_PATTERN",
        "d2bddfd224cd54068a491968fc1607a764351c748d0a762108aac3edd28e26ab",
    ),
    (
        "SAFE_MIN",
        "f0fc891a73fdef5f734382c629f00f0ed4762464363c0957c9b9dc9764efa777",
    ),
    (
        "SAFE_MAX",
        "875d88c5fae809ecc12220410f97e1550ac669f8b0d852b003a1e7bfc0fffb43",
    ),
];

const HELPER_REGIONS: &[(&str, &str)] = &[
    (
        "initialState",
        "5a0ad4683da1aaf6f37beca885e0c24dc11216cdb5ddc9778f3e581fc5fe5181",
    ),
    (
        "errorReply",
        "94919f1f022698709314f6e2e9b595b0911be19e15672c650acc1ce52548bf7a",
    ),
    (
        "isKey",
        "7d450cbf03c53dbf5f964ecc9e9858c23fb9d7727fbe89f747c8f0ab5d0836f5",
    ),
    (
        "isSafeInteger",
        "4e6b1280e18bf5466208d755b4be3eaf4d49d65ddca56de1f21d64457bd58292",
    ),
    (
        "checksumOf",
        "05a4e1d445f78ae11b1072d0a23be917a493c61fc1c0af83fc695983b02dc7eb",
    ),
];

const REDUCE_HEADER: &str = "ae192c2f60d73c93300f490d097232d318a9d36a946bd4b970dcc0f52e81b244";

const REDUCE_REGIONS: &[(&str, &str)] = &[
    (
        "command_guard",
        "d3fb3c2451ddd1f531dfcc3315442403e01d4fbc0edb032f987621051361fe9b",
    ),
    (
        "op_binding",
        "2b6b28e8aa31cd7bdcbdcd48e31b26d1835e1da7aeaa1498d43f99c88f988f86",
    ),
    (
        "op_type_guard",
        "0e07d32e7567b51f44d60507056e38422bd06c87030e6efc077a219dc271a771",
    ),
    (
        "ready_branch",
        "4449ccc08382d4b3de768839892b4b7f23f5b54b537bb0ff7defd5c37cbcfb26",
    ),
    (
        "snapshot_branch",
        "1fc8f11584120d0ffe349f1d5eeb67d91dbb65d20ff4fc4bd1a913aff0ff59ec",
    ),
    (
        "shutdown_branch",
        "49ac06c8d9862e63cd6395e1c42d86e2778c369e62bd0bfc53c5295aedd38613",
    ),
    (
        "unknown_op_guard",
        "c0fdbe70bf2ac1ac241955682fc234226ee102b3d6573eee3be22902dc481e19",
    ),
    (
        "key_binding",
        "9d84c800a2f8c8ae326f72bf936e8c09a0df604119a5249db6004c7834231911",
    ),
    (
        "key_guard",
        "7b18b5849ebc6b30e8488ee4805ddebe2ff9ac4d1297a96946a5913248c681c8",
    ),
    (
        "get_branch",
        "2aa318f9c4d5dbe269bd4efcc4f982a90143ea0597fa8a54b14943c844c07410",
    ),
    (
        "seq_binding",
        "d1f164e243e2cba42f8329e65991ef3430165c1660b79a3965c23f6a59318949",
    ),
    (
        "seq_guard",
        "31d8058595bca902b39c24b373d469528d8bcf503dfc3ab370660cb77d144ebc",
    ),
    (
        "value_guard",
        "f03eddb7a1208e36798ac864e661dc4b88255686de31f6085b72e7c7bee58610",
    ),
    (
        "sequence_increment_guard",
        "9ba7d81a334d0cd98410f8a2bc718dc059cf914b77e55740d7b4f00d4c53434e",
    ),
    (
        "add_branch",
        "7bf9433e204b20a7734aa160c840ec2a65e090cefc92b7a464bd7123ef520eb3",
    ),
    (
        "set_branch",
        "78a7037363fd7d4da51a4c8eda2e9eb472ade855a3a22febd11b398c54c59638",
    ),
    (
        "delete_lookup_binding",
        "c22d1cf97c0219b9496498507cde0ff37c97682eecea5ecd3fac830113e2fcc7",
    ),
    (
        "delete_missing_guard",
        "b906b9b6b4dab55125a5364aa07f7c825b4624a10ede8849ce53f2768fec0ac7",
    ),
    (
        "deleted_version_binding",
        "fa1dcdcd60e98fe09956e31091a6378ff981f7ee582fd2f0973a7666d898aff5",
    ),
    (
        "delete_row_effect",
        "a7ed19a443da6cec5c011a8e53894de9eeabf3a148edc9cc191eb4c3bbc8a199",
    ),
    (
        "sequence_write",
        "585a000ca7bd45a7c0b78fc711d21da4ff53d8cdae7cc5278a6b3e971bebdf58",
    ),
    (
        "delete_reply",
        "c6267d50bb6893c212b10c40ea14048ed91609c6b6624ecbc45a5d0b2c936478",
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{contract, inference};
    use serde_json::Value;

    fn base_value() -> Option<Value> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for path in [
            root.join("build/graph.json"),
            root.join("build/direct/base.json"),
        ] {
            if let Ok(bytes) = std::fs::read(path) {
                if let Ok(value) = serde_json::from_slice(&bytes) {
                    return Some(value);
                }
            }
        }
        None
    }

    fn prepared(value: &Value) -> Graph<'_> {
        let evidence = contract::derive(value).unwrap();
        let facts = inference::infer(value, &evidence).unwrap();
        let mut graph = Graph::parse(value).unwrap();
        graph.inferred = Some(facts);
        graph
    }

    fn direct_sources(value: &Value) -> R<Vec<(&'static str, String)>> {
        prepared(value).direct()
    }

    #[test]
    fn actual_graph_regions_and_controls() {
        let Some(value) = base_value() else { return };
        let files = direct_sources(&value).unwrap();
        let names: BTreeSet<&str> = files.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            BTreeSet::from(["kernel_checksum.rs", "kernel_key.rs", "main.rs"])
        );
        assert_eq!(files, direct_sources(&value).unwrap());

        let raw = Graph::parse(&value).unwrap();
        assert!(raw.direct().is_err(), "inference must be required");

        let mut label = value.clone();
        let fragment = label["nodes"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|node| node["type"] == "string_fragment" && node["attrs"]["token"] == "result")
            .unwrap();
        fragment["attrs"]["token"] = Value::String("outcome".into());
        let changed = direct_sources(&label).unwrap();
        assert!(changed
            .iter()
            .any(|(name, code)| *name == "main.rs" && code.contains("outcome")));

        for (old, new) in [("deleted_version", "removed_version"), ("items", "entries")] {
            let mut label = value.clone();
            let field = label["nodes"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|node| node["type"] == "property_identifier" && node["attrs"]["token"] == old)
                .unwrap();
            field["attrs"]["token"] = Value::String(new.into());
            let changed = direct_sources(&label).unwrap();
            assert!(changed
                .iter()
                .any(|(name, code)| *name == "main.rs" && code.contains(new)));
        }

        for (tag, old, new) in [
            ("checksum sort", "sort", "reverse"),
            ("response op guard", "snapshot", "snap"),
        ] {
            let mut bad = value.clone();
            let node = bad["nodes"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|node| {
                    matches!(
                        node["type"].as_str(),
                        Some("property_identifier" | "string_fragment")
                    ) && node["attrs"]["token"] == old
                })
                .unwrap();
            node["attrs"]["token"] = Value::String(new.into());
            assert!(direct_sources(&bad).is_err(), "{tag}");
        }

        let mut bad_inference = prepared(&value);
        bad_inference.inferred.as_mut().unwrap()["evidence"]["graph"]["reduce_body_id"] =
            Value::from(0);
        assert!(bad_inference.direct().is_err(), "inference mismatch");
    }
}
