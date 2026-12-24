use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Write};
use std::process::ExitCode;

const PARSER_NAME: &str = "j12-heap-parser-v1";
const FORM_NONE: u8 = 0;
const FORM_RAW_REPLY: u8 = 1;
const FORM_SYNTAX_HIGHLIGHTED: u8 = 2;
const FORM_RENDERED_BULLET_ROW: u8 = 3;
const FORM_PROMPT_PLAIN: u8 = 4;
const FORM_PROMPT_RENDERED: u8 = 5;
const FORM_REPLY_MARKER: u8 = 6;

#[derive(Deserialize)]
struct SnapshotFile {
    snapshot: Header,
    nodes: Vec<u64>,
    edges: Vec<u64>,
    #[serde(default)]
    strings: Vec<String>,
}

#[derive(Deserialize)]
struct Header {
    meta: Meta,
    node_count: u64,
    edge_count: u64,
    #[serde(default)]
    extra_native_bytes: Option<u64>,
}

#[derive(Deserialize)]
struct Meta {
    node_fields: Vec<String>,
    node_types: Vec<Value>,
    edge_fields: Vec<String>,
    edge_types: Vec<Value>,
}

#[derive(Clone)]
struct NodeFieldIdx {
    type_: usize,
    name: usize,
    self_size: usize,
    edge_count: usize,
}

#[derive(Clone)]
struct EdgeFieldIdx {
    type_: usize,
    name_or_index: Option<usize>,
    to_node: usize,
}

struct Graph {
    f: usize,
    ef: usize,
    node_type: Vec<u16>,
    node_name: Vec<u32>,
    node_self: Vec<u64>,
    node_ec: Vec<u32>,
    edge_start: Vec<usize>,
    edges: Vec<u64>,
    et_field: usize,
    en_field: Option<usize>,
    eto_field: usize,
    strings: Vec<String>,
    type_names: Vec<String>,
    edge_kind_names: Vec<String>,
}

impl Graph {
    #[inline]
    fn type_of(&self, i: usize) -> &str {
        let idx = self.node_type[i] as usize;
        self.type_names
            .get(idx)
            .map(|s| s.as_str())
            .unwrap_or("unknown")
    }

    #[inline]
    fn edge_kind_idx(&self, node: usize, k: usize) -> (usize, u64, usize) {
        let base = self.edge_start[node] * self.ef + k * self.ef;
        let et = self.edges[base + self.et_field] as usize;
        let ni = self
            .en_field
            .map(|f| self.edges[base + f])
            .unwrap_or(0);
        let raw_to = self.edges[base + self.eto_field] as usize;
        let to = raw_to / self.f;
        (et, ni, to)
    }

    #[inline]
    fn edge_kind_name(&self, idx: usize) -> &str {
        self.edge_kind_names
            .get(idx)
            .map(|s| s.as_str())
            .unwrap_or("unknown")
    }

    #[inline]
    fn edge_name(&self, ni: u64) -> &str {
        let idx = ni as usize;
        self.strings
            .get(idx)
            .map(|s| s.as_str())
            .unwrap_or("")
    }

    fn object_role(&self, node: usize) -> &'static str {
        let mut has_delta = false;
        let mut has_content = false;
        let mut has_state = false;
        let mut has_children = false;
        let mut has_meta = false;
        for k in 0..self.node_ec[node] as usize {
            let (et, ni, _to) = self.edge_kind_idx(node, k);
            let kind = self.edge_kind_name(et);
            if kind != "property" && kind != "context" {
                continue;
            }
            let name = self.edge_name(ni);
            match name {
                "deltaContent" => has_delta = true,
                "text" | "content" => has_content = true,
                "memoizedState" | "baseState" | "lastRenderedState" => has_state = true,
                "children" => has_children = true,
                "previousUserMessage" | "summary" | "title" | "name" => has_meta = true,
                _ => {}
            }
        }
        if has_delta {
            "sse_delta_holder"
        } else if has_state {
            "ui_state_holder"
        } else if has_children {
            "render_children_holder"
        } else if has_content {
            "message_content_holder"
        } else if has_meta {
            "session_or_message_holder"
        } else {
            "other_object_holder"
        }
    }
}

#[derive(Default, Clone)]
struct Agg {
    count: u64,
    shallow_bytes: u64,
}

impl Agg {
    fn add(&mut self, n: u64, bytes: u64) {
        self.count = self.count.saturating_add(n);
        self.shallow_bytes = self.shallow_bytes.saturating_add(bytes);
    }
    fn to_json(&self) -> Value {
        json!({"node_count": self.count, "shallow_bytes": self.shallow_bytes})
    }
}

struct LeadLeaf {
    node: u32,
    str_idx: u32,
    form: u8,
    self_bytes: u64,
}

struct RetainerAgg {
    edge_count: u64,
    parents: HashSet<u32>,
    parent_shallow_bytes: u64,
}

impl RetainerAgg {
    fn new() -> Self {
        Self {
            edge_count: 0,
            parents: HashSet::new(),
            parent_shallow_bytes: 0,
        }
    }
    fn add(&mut self, parent: u32, parent_self: u64) {
        self.edge_count = self.edge_count.saturating_add(1);
        if self.parents.insert(parent) {
            self.parent_shallow_bytes = self.parent_shallow_bytes.saturating_add(parent_self);
        }
    }
    fn to_json(&self) -> Value {
        json!({
            "edge_count": self.edge_count,
            "unique_parent_count": self.parents.len() as u64,
            "unique_parent_shallow_bytes": self.parent_shallow_bytes,
        })
    }
}

#[derive(Default)]
struct ShapeAgg {
    count: u64,
    shallow_bytes: u64,
    min_depth: usize,
    max_depth: usize,
}

fn safe_token(s: &str) -> String {
    if !s.is_empty()
        && s.len() <= 48
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '_' || c == '-')
    {
        s.to_string()
    } else {
        "unknown".to_string()
    }
}

fn extract_name_list(v: &Value) -> Result<Vec<String>, &'static str> {
    let arr = v.as_array().ok_or("meta_types_not_array")?;
    if let Some(first) = arr.first() {
        if let Some(inner) = first.as_array() {
            let mut out = Vec::with_capacity(inner.len());
            for item in inner {
                let s = item.as_str().ok_or("meta_type_not_string")?;
                out.push(safe_token(s));
            }
            return Ok(out);
        }
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or("meta_type_not_string")?;
        out.push(safe_token(s));
    }
    Ok(out)
}

fn find_field(fields: &[String], name: &str) -> Option<usize> {
    fields.iter().position(|f| f == name)
}

fn has_prefix_then_digits(bytes: &[u8], start: usize, prefix: &[u8], digits: usize) -> bool {
    if start + prefix.len() + digits > bytes.len() {
        return false;
    }
    if &bytes[start..start + prefix.len()] != prefix {
        return false;
    }
    let dstart = start + prefix.len();
    bytes[dstart..dstart + digits]
        .iter()
        .all(|b| b.is_ascii_digit())
}

fn contains_prefix_digits(bytes: &[u8], prefix: &[u8], digits: usize) -> bool {
    if bytes.len() < prefix.len() + digits {
        return false;
    }
    for start in 0..=(bytes.len() - prefix.len() - digits) {
        if bytes[start] == prefix[0]
            && has_prefix_then_digits(bytes, start, prefix, digits)
        {
            return true;
        }
    }
    false
}

fn has_record_row_marker(bytes: &[u8]) -> bool {
    let needle = b"record_";
    if bytes.len() < needle.len() + 4 {
        return false;
    }
    for start in 0..=(bytes.len() - needle.len() - 3) {
        if bytes[start] != needle[0] || &bytes[start..start + needle.len()] != needle {
            continue;
        }
        let mut j = start + needle.len();
        let d1 = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j == d1 || j >= bytes.len() || bytes[j] != b'_' {
            continue;
        }
        let mut k = j + 1;
        let d2 = k;
        while k < bytes.len() && bytes[k].is_ascii_digit() {
            k += 1;
        }
        if k > d2 {
            return true;
        }
    }
    false
}

fn classify_content(s: &str) -> u8 {
    let bytes = s.as_bytes();
    let prompt = contains_prefix_digits(bytes, b"CTXMARK_", 4);
    let end = contains_prefix_digits(bytes, b"ENDREPLY", 4);
    let record = has_record_row_marker(bytes);
    if prompt {
        let chars = s.chars().count();
        if s.contains('\u{276f}') || chars > 50 {
            FORM_PROMPT_RENDERED
        } else {
            FORM_PROMPT_PLAIN
        }
    } else if record {
        if s.contains('\u{1b}') {
            if s.contains('\u{25cf}') {
                FORM_RENDERED_BULLET_ROW
            } else {
                FORM_SYNTAX_HIGHLIGHTED
            }
        } else {
            FORM_RAW_REPLY
        }
    } else if end {
        FORM_REPLY_MARKER
    } else {
        FORM_NONE
    }
}

fn form_name(form: u8) -> &'static str {
    match form {
        FORM_RAW_REPLY => "raw_reply_content",
        FORM_SYNTAX_HIGHLIGHTED => "syntax_highlighted_row",
        FORM_RENDERED_BULLET_ROW => "rendered_bullet_row",
        FORM_PROMPT_PLAIN => "plain_prompt_marker",
        FORM_PROMPT_RENDERED => "rendered_prompt_row",
        FORM_REPLY_MARKER => "reply_marker_only",
        _ => "none",
    }
}

fn form_in_syntax_rows(form: u8) -> bool {
    matches!(
        form,
        FORM_SYNTAX_HIGHLIGHTED | FORM_RENDERED_BULLET_ROW | FORM_PROMPT_RENDERED
    )
}

fn edge_name_category(kind: &str, name: &str) -> &'static str {
    match kind {
        "element" | "hidden" => "indexed",
        "weak" => "weak",
        "context" => "context_slot",
        "shortcut" => "shortcut",
        "internal" => match name {
            "parent" => "slice_parent_edge",
            "first" | "second" => "concat_component_edge",
            _ => "internal_named",
        },
        "property" => match name {
            "deltaContent" => "sse_delta_content",
            "text" | "content" => "message_content",
            "memoizedState" | "baseState" | "lastRenderedState" => "ui_state",
            "children" => "render_children",
            "previousUserMessage" | "summary" | "title" | "name" => "session_or_message_meta",
            _ => "other_named_property",
        },
        _ => "other_edge",
    }
}

struct Args {
    snapshot: String,
    turn: u32,
    max_nodes: usize,
    max_edges: usize,
    cap_chars: usize,
}

fn parse_args() -> Result<Args, &'static str> {
    let mut snapshot: Option<String> = None;
    let mut turn: Option<u32> = None;
    let mut max_nodes = 20_000_000usize;
    let mut max_edges = 120_000_000usize;
    let mut cap_chars = 1024usize;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--snapshot" => snapshot = it.next(),
            "--turn" => {
                turn = it
                    .next()
                    .and_then(|v| v.parse::<u32>().ok())
            }
            "--max-nodes" => {
                if let Some(v) = it.next().and_then(|v| v.parse::<usize>().ok()) {
                    max_nodes = v;
                }
            }
            "--max-edges" => {
                if let Some(v) = it.next().and_then(|v| v.parse::<usize>().ok()) {
                    max_edges = v;
                }
            }
            "--cap-chars" => {
                if let Some(v) = it.next().and_then(|v| v.parse::<usize>().ok()) {
                    cap_chars = v;
                }
            }
            _ => return Err("unknown_argument"),
        }
    }
    let snapshot = snapshot.ok_or("missing_snapshot")?;
    let turn = turn.ok_or("missing_turn")?;
    if max_nodes == 0 || max_edges == 0 || cap_chars == 0 {
        return Err("invalid_limit");
    }
    Ok(Args {
        snapshot,
        turn,
        max_nodes,
        max_edges,
        cap_chars,
    })
}

fn run(args: &Args) -> Result<Value, &'static str> {
    let file = File::open(&args.snapshot).map_err(|_| "snapshot_open_failed")?;
    let reader = BufReader::with_capacity(1024 * 1024, file);
    let raw: SnapshotFile =
        serde_json::from_reader(reader).map_err(|_| "snapshot_json_parse_failed")?;

    let f = raw.snapshot.meta.node_fields.len();
    let ef = raw.snapshot.meta.edge_fields.len();
    if f == 0 || ef == 0 {
        return Err("empty_snapshot_schema");
    }
    let nf = NodeFieldIdx {
        type_: find_field(&raw.snapshot.meta.node_fields, "type").ok_or("missing_node_type_field")?,
        name: find_field(&raw.snapshot.meta.node_fields, "name").ok_or("missing_node_name_field")?,
        self_size: find_field(&raw.snapshot.meta.node_fields, "self_size")
            .ok_or("missing_node_self_size_field")?,
        edge_count: find_field(&raw.snapshot.meta.node_fields, "edge_count")
            .ok_or("missing_node_edge_count_field")?,
    };
    let efi = EdgeFieldIdx {
        type_: find_field(&raw.snapshot.meta.edge_fields, "type").ok_or("missing_edge_type_field")?,
        name_or_index: find_field(
            &raw.snapshot.meta.edge_fields,
            "name_or_index",
        ),
        to_node: find_field(&raw.snapshot.meta.edge_fields, "to_node")
            .ok_or("missing_edge_to_node_field")?,
    };
    let n = raw.snapshot.node_count as usize;
    let ec = raw.snapshot.edge_count as usize;
    if n == 0 || n > args.max_nodes || ec > args.max_edges {
        return Err("snapshot_limit_exceeded");
    }
    if raw.nodes.len() != n.saturating_mul(f) {
        return Err("nodes_length_mismatch");
    }
    if raw.edges.len() != ec.saturating_mul(ef) {
        return Err("edges_length_mismatch");
    }
    let type_names = extract_name_list(
        raw.snapshot
            .meta
            .node_types
            .first()
            .ok_or("missing_node_types")?,
    )?;
    let edge_kind_names = extract_name_list(
        raw.snapshot
            .meta
            .edge_types
            .first()
            .ok_or("missing_edge_types")?,
    )?;
    if type_names.is_empty() || edge_kind_names.is_empty() {
        return Err("empty_type_vocabulary");
    }

    let mut node_type = Vec::with_capacity(n);
    let mut node_name = Vec::with_capacity(n);
    let mut node_self = Vec::with_capacity(n);
    let mut node_ec = Vec::with_capacity(n);
    let mut edge_start = Vec::with_capacity(n + 1);
    let mut acc_edges = 0usize;
    let mut node_type_counts: BTreeMap<String, Agg> = BTreeMap::new();
    let mut heap_self_total: u64 = 0;
    for i in 0..n {
        let base = i * f;
        let t_idx = raw.nodes[base + nf.type_] as usize;
        if t_idx >= type_names.len() {
            return Err("node_type_out_of_range");
        }
        let name_idx = raw.nodes[base + nf.name] as usize;
        if name_idx >= raw.strings.len() {
            return Err("node_name_out_of_range");
        }
        let self_bytes = raw.nodes[base + nf.self_size];
        let edge_count = raw.nodes[base + nf.edge_count] as usize;
        if edge_count > args.max_edges {
            return Err("node_edge_count_limit");
        }
        node_type.push(t_idx as u16);
        node_name.push(name_idx as u32);
        node_self.push(self_bytes);
        node_ec.push(edge_count as u32);
        edge_start.push(acc_edges);
        acc_edges = acc_edges
            .checked_add(edge_count)
            .ok_or("edge_count_overflow")?;
        heap_self_total = heap_self_total.saturating_add(self_bytes);
        let tname = type_names[t_idx].clone();
        node_type_counts
            .entry(tname)
            .or_default()
            .add(1, self_bytes);
    }
    if acc_edges != ec {
        return Err("sum_edge_counts_mismatch");
    }
    edge_start.push(ec);

    let graph = Graph {
        f,
        ef,
        node_type,
        node_name,
        node_self,
        node_ec,
        edge_start,
        edges: raw.edges,
        et_field: efi.type_,
        en_field: efi.name_or_index,
        eto_field: efi.to_node,
        strings: raw.strings,
        type_names,
        edge_kind_names,
    };
    let extra_native_bytes = raw.snapshot.extra_native_bytes.unwrap_or(0);
    drop(raw.nodes);

    // Cache content classification per strings-table entry.
    let mut str_form = vec![FORM_NONE; graph.strings.len()];
    for (idx, s) in graph.strings.iter().enumerate() {
        let form = classify_content(s);
        if form != FORM_NONE {
            str_form[idx] = form;
        }
    }

    // Leaf synthetic content nodes (V8 string representations).
    let mut node_form = vec![FORM_NONE; n];
    let mut leaves: Vec<LeadLeaf> = Vec::new();
    for i in 0..n {
        let t = graph.type_of(i);
        if t == "string" || t == "concatenated string" || t == "sliced string" {
            let si = graph.node_name[i] as usize;
            let form = str_form.get(si).copied().unwrap_or(FORM_NONE);
            if form != FORM_NONE {
                node_form[i] = form;
                leaves.push(LeadLeaf {
                    node: i as u32,
                    str_idx: si as u32,
                    form,
                    self_bytes: graph.node_self[i],
                });
            }
        }
    }

    // Derived sliced or concatenated string fragments that retain a synthetic string.
    let mut derived = vec![false; n];
    let mut fragment_candidates: Vec<(u32, u32)> = Vec::new();
    for i in 0..n {
        let t = graph.type_of(i);
        if t != "sliced string" && t != "concatenated string" {
            continue;
        }
        for k in 0..graph.node_ec[i] as usize {
            let (et, ni, to) = graph.edge_kind_idx(i, k);
            if to >= n {
                return Err("edge_to_node_out_of_range");
            }
            let kind = graph.edge_kind_name(et);
            if kind == "internal" {
                let name = graph.edge_name(ni);
                if name == "parent" || name == "first" || name == "second" {
                    fragment_candidates.push((i as u32, to as u32));
                }
            }
        }
    }
    loop {
        let mut changed = false;
        for &(child, parent) in &fragment_candidates {
            let c = child as usize;
            let p = parent as usize;
            if !derived[c]
                && node_form[c] == FORM_NONE
                && (node_form[p] != FORM_NONE || derived[p])
            {
                derived[c] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Per-form leaf shallow bytes and observed serialized chars.
    let mut form_stats: BTreeMap<String, Value> = BTreeMap::new();
    let mut form_aggs: HashMap<u8, (u64, u64, u64)> = HashMap::new();
    let mut leaf_truncated_count: u64 = 0;
    let mut leaf_truncated_bytes: u64 = 0;
    let mut originals_self_total: u64 = 0;
    let mut originals_shallow: HashMap<String, Agg> = HashMap::new();
    for leaf in &leaves {
        let s = &graph.strings[leaf.str_idx as usize];
        let chars = s.chars().count();
        let truncated = chars >= args.cap_chars;
        if truncated {
            leaf_truncated_count += 1;
            leaf_truncated_bytes = leaf_truncated_bytes.saturating_add(leaf.self_bytes);
        }
        originals_self_total = originals_self_total.saturating_add(leaf.self_bytes);
        let t = graph.type_of(leaf.node as usize).to_string();
        originals_shallow.entry(t).or_default().add(1, leaf.self_bytes);
        let e = form_aggs.entry(leaf.form).or_insert((0, 0, 0));
        e.0 += 1;
        e.1 = e.1.saturating_add(leaf.self_bytes);
        e.2 = e.2.saturating_add(chars as u64);
    }
    for (form, (count, bytes, chars)) in &form_aggs {
        form_stats.insert(
            form_name(*form).to_string(),
            json!({
                "node_count": count,
                "shallow_bytes": bytes,
                "observed_serialized_chars_sum": chars,
                "snapshot_truncated_nodes": leaves.iter().filter(|l| l.form == *form && graph.strings[l.str_idx as usize].chars().count() >= args.cap_chars).count(),
            }),
        );
    }

    // Detected marker families (labels only; no raw synthetic content).
    let mut marker_families: BTreeMap<&str, u64> = BTreeMap::new();
    marker_families.insert("prompt_marker_pattern", 0);
    marker_families.insert("reply_marker_pattern", 0);
    marker_families.insert("row_identifier_pattern", 0);
    for leaf in &leaves {
        match leaf.form {
            FORM_PROMPT_PLAIN | FORM_PROMPT_RENDERED => {
                *marker_families.entry("prompt_marker_pattern").or_default() += 1;
            }
            FORM_REPLY_MARKER => {
                *marker_families.entry("reply_marker_pattern").or_default() += 1;
            }
            FORM_RAW_REPLY
            | FORM_SYNTAX_HIGHLIGHTED
            | FORM_RENDERED_BULLET_ROW => {
                *marker_families.entry("row_identifier_pattern").or_default() += 1;
            }
            _ => {}
        }
    }

    // Direct retaining-edge attribution (strong edges only; weak edges counted separately).
    let mut leaf_retainers: BTreeMap<String, RetainerAgg> = BTreeMap::new();
    let mut frag_retainers: BTreeMap<String, RetainerAgg> = BTreeMap::new();
    let mut weak_edges_to_synthetic: u64 = 0;
    let mut object_roles: BTreeMap<String, RetainerAgg> = BTreeMap::new();
    let mut leaf_direct_types: BTreeMap<String, (HashSet<u32>, u64, u64)> = BTreeMap::new();
    let mut leaf_direct_edge_categories: BTreeMap<String, u64> = BTreeMap::new();
    let mut direct_object_parents: HashSet<u32> = HashSet::new();
    for i in 0..n {
        let pt = graph.type_of(i).to_string();
        let pself = graph.node_self[i];
        for k in 0..graph.node_ec[i] as usize {
            let (et, ni, to) = graph.edge_kind_idx(i, k);
            if to >= n {
                return Err("edge_to_node_out_of_range");
            }
            if node_form[to] == FORM_NONE && !derived[to] {
                continue;
            }
            let kind = graph.edge_kind_name(et);
            if kind == "weak" {
                weak_edges_to_synthetic = weak_edges_to_synthetic.saturating_add(1);
                continue;
            }
            let name = graph.edge_name(ni);
            let cat = edge_name_category(kind, name);
            let ekey = format!("{}|{}", kind, cat);
            *leaf_direct_edge_categories.entry(ekey).or_default() += 1;
            if node_form[to] != FORM_NONE {
                leaf_retainers
                    .entry(format!("{}|{}|{}", pt, kind, cat))
                    .or_insert_with(RetainerAgg::new)
                    .add(i as u32, pself);
                let entry = leaf_direct_types
                    .entry(pt.clone())
                    .or_insert_with(|| (HashSet::new(), 0, 0));
                if entry.0.insert(i as u32) {
                    entry.2 = entry.2.saturating_add(pself);
                }
                entry.1 = entry.1.saturating_add(1);
                if pt == "object" {
                    direct_object_parents.insert(i as u32);
                }
            } else {
                frag_retainers
                    .entry(format!("{}|{}|{}", pt, kind, cat))
                    .or_insert_with(RetainerAgg::new)
                    .add(i as u32, pself);
            }
        }
    }
    for &obj in &direct_object_parents {
        let role = graph.object_role(obj as usize);
        object_roles
            .entry(role.to_string())
            .or_insert_with(RetainerAgg::new)
            .add(obj, graph.node_self[obj as usize]);
    }

    // Count derived fragment nodes by representation.
    let mut fragment_by_type: HashMap<String, Agg> = HashMap::new();
    let mut fragment_total: Agg = Agg::default();
    for i in 0..n {
        if derived[i] {
            let t = graph.type_of(i).to_string();
            let selfb = graph.node_self[i];
            fragment_total.add(1, selfb);
            fragment_by_type.entry(t).or_default().add(1, selfb);
        }
    }

    // Bounded reverse retention neighborhood (strong edges, depth <= 3).
    let max_depth: u8 = 3;
    let mut rev_dist = vec![255u8; n];
    for leaf in &leaves {
        rev_dist[leaf.node as usize] = 0;
    }
    for depth in 1..=max_depth {
        for i in 0..n {
            if rev_dist[i] != 255 {
                continue;
            }
            for k in 0..graph.node_ec[i] as usize {
                let (et, _ni, to) = graph.edge_kind_idx(i, k);
                if to >= n {
                    return Err("edge_to_node_out_of_range");
                }
                if graph.edge_kind_name(et) == "weak" {
                    continue;
                }
                if rev_dist[to] == depth - 1 {
                    rev_dist[i] = depth;
                    break;
                }
            }
        }
    }

    let mut categories: BTreeMap<&'static str, Agg> = BTreeMap::new();
    let mut category_by_node_type: BTreeMap<String, BTreeMap<String, Agg>> = BTreeMap::new();
    let mut neighborhood_by_distance: BTreeMap<String, Agg> = BTreeMap::new();
    let mut neighborhood_by_distance_type: BTreeMap<String, BTreeMap<String, Agg>> =
        BTreeMap::new();
    let mut arrays_by_distance: BTreeMap<String, Agg> = BTreeMap::new();
    let mut neighborhood_total: Agg = Agg::default();
    for i in 0..n {
        let d = rev_dist[i];
        let typ = graph.type_of(i).to_string();
        let selfb = graph.node_self[i];
        let mut cat_name: Option<&'static str> = None;
        if node_form[i] != FORM_NONE {
            cat_name = Some(if form_in_syntax_rows(node_form[i]) {
                "syntax_rows"
            } else {
                "strings"
            });
        } else if derived[i] {
            cat_name = Some("syntax_rows");
        } else if d <= max_depth {
            cat_name = Some(if typ == "array" { "arrays" } else { "other" });
        }
        if let Some(cat) = cat_name {
            categories.entry(cat).or_default().add(1, selfb);
            category_by_node_type
                .entry(cat.to_string())
                .or_default()
                .entry(typ.clone())
                .or_default()
                .add(1, selfb);
        }
        if d <= max_depth {
            neighborhood_total.add(1, selfb);
            neighborhood_by_distance
                .entry(format!("depth_{}", d))
                .or_default()
                .add(1, selfb);
            neighborhood_by_distance_type
                .entry(format!("depth_{}", d))
                .or_default()
                .entry(typ.clone())
                .or_default()
                .add(1, selfb);
            if typ == "array" {
                arrays_by_distance
                    .entry(format!("depth_{}", d))
                    .or_default()
                    .add(1, selfb);
            }
        }
    }

    // Shortest strong retention chains from snapshot root node 0.
    let mut rdist = vec![-1i32; n];
    let mut pred_node = vec![u32::MAX; n];
    let mut pred_et = vec![0u8; n];
    let mut queue: Vec<u32> = Vec::with_capacity(n);
    rdist[0] = 0;
    queue.push(0);
    let mut head = 0usize;
    while head < queue.len() {
        let u = queue[head] as usize;
        head += 1;
        let next_dist = rdist[u] + 1;
        for k in 0..graph.node_ec[u] as usize {
            let (et, _ni, to) = graph.edge_kind_idx(u, k);
            if to >= n {
                return Err("edge_to_node_out_of_range");
            }
            if graph.edge_kind_name(et) == "weak" {
                continue;
            }
            if rdist[to] == -1 {
                rdist[to] = next_dist;
                pred_node[to] = u as u32;
                if et > 255 {
                    return Err("edge_type_out_of_range");
                }
                pred_et[to] = et as u8;
                queue.push(to as u32);
            }
        }
    }

    let make_shape = |node: usize| -> Option<(usize, String)> {
        let depth = rdist[node];
        if depth < 0 {
            return None;
        }
        let mut steps: Vec<(u8, String)> = Vec::new();
        let mut cur = node;
        let mut guard = 0usize;
        while cur != 0 && guard < n {
            guard += 1;
            let p = pred_node[cur];
            if p == u32::MAX {
                break;
            }
            let et = pred_et[cur];
            steps.push((et, graph.type_of(cur).to_string()));
            cur = p as usize;
        }
        if cur != 0 {
            return Some((depth as usize, "unresolved".to_string()));
        }
        steps.reverse();
        let mut toks: Vec<String> = Vec::new();
        let mut idx = 0usize;
        while idx < steps.len() {
            let (et, ref ct) = steps[idx];
            let kind = graph.edge_kind_name(et as usize).to_string();
            let mut count = 1usize;
            while idx + count < steps.len()
                && steps[idx + count].0 == et
                && steps[idx + count].1 == *ct
            {
                count += 1;
            }
            if count == 1 {
                toks.push(format!("{}<{}>", ct, kind));
            } else {
                toks.push(format!("{}<{}>x{}", ct, kind, count));
            }
            idx += count;
        }
        let shape = if toks.len() <= 12 {
            format!("root > {}", toks.join(" > "))
        } else {
            format!(
                "root > {} > ... > {}",
                toks[..5].join(" > "),
                toks[toks.len() - 4..].join(" > ")
            )
        };
        Some((depth as usize, shape))
    };

    let mut shape_stats: HashMap<String, ShapeAgg> = HashMap::new();
    let mut form_shape_stats: HashMap<u8, HashMap<String, ShapeAgg>> = HashMap::new();
    let mut depths: Vec<usize> = Vec::new();
    let mut reachable_leaves: u64 = 0;
    let mut unreachable_leaves: u64 = 0;
    let mut form_depths: HashMap<u8, Vec<usize>> = HashMap::new();
    for leaf in &leaves {
        let node = leaf.node as usize;
        if let Some((depth, shape)) = make_shape(node) {
            reachable_leaves += 1;
            depths.push(depth);
            form_depths.entry(leaf.form).or_default().push(depth);
            let e = shape_stats.entry(shape.clone()).or_default();
            if e.count == 0 {
                e.min_depth = depth;
                e.max_depth = depth;
            } else {
                e.min_depth = e.min_depth.min(depth);
                e.max_depth = e.max_depth.max(depth);
            }
            e.count += 1;
            e.shallow_bytes = e.shallow_bytes.saturating_add(leaf.self_bytes);
            let fe = form_shape_stats
                .entry(leaf.form)
                .or_default()
                .entry(shape)
                .or_default();
            if fe.count == 0 {
                fe.min_depth = depth;
                fe.max_depth = depth;
            } else {
                fe.min_depth = fe.min_depth.min(depth);
                fe.max_depth = fe.max_depth.max(depth);
            }
            fe.count += 1;
            fe.shallow_bytes = fe.shallow_bytes.saturating_add(leaf.self_bytes);
        } else {
            unreachable_leaves += 1;
        }
    }
    let depth_summary = |mut vals: Vec<usize>| -> Value {
        if vals.is_empty() {
            return json!({
                "count": 0, "min": null, "median": null, "max": null,
                "buckets": {}
            });
        }
        vals.sort_unstable();
        let min = vals[0];
        let max = vals[vals.len() - 1];
        let median = vals[vals.len() / 2];
        let mut b_le5 = 0u64;
        let mut b_6_10 = 0u64;
        let mut b_11_20 = 0u64;
        let mut b_21_50 = 0u64;
        let mut b_gt50 = 0u64;
        for &v in &vals {
            if v <= 5 {
                b_le5 += 1;
            } else if v <= 10 {
                b_6_10 += 1;
            } else if v <= 20 {
                b_11_20 += 1;
            } else if v <= 50 {
                b_21_50 += 1;
            } else {
                b_gt50 += 1;
            }
        }
        json!({
            "count": vals.len() as u64,
            "min": min,
            "median": median,
            "max": max,
            "buckets": {
                "le_5": b_le5,
                "6_to_10": b_6_10,
                "11_to_20": b_11_20,
                "21_to_50": b_21_50,
                "gt_50": b_gt50,
            }
        })
    };
    let top_shapes = |map: &HashMap<String, ShapeAgg>, limit: usize| -> Vec<Value> {
        let mut items: Vec<(&String, &ShapeAgg)> = map.iter().collect();
        items.sort_by(|a, b| {
            b.1.count
                .cmp(&a.1.count)
                .then_with(|| b.1.shallow_bytes.cmp(&a.1.shallow_bytes))
                .then_with(|| a.0.cmp(b.0))
        });
        items
            .into_iter()
            .take(limit)
            .map(|(shape, agg)| {
                json!({
                    "shape": shape,
                    "leaf_node_count": agg.count,
                    "leaf_shallow_bytes": agg.shallow_bytes,
                    "depth_min": agg.min_depth,
                    "depth_max": agg.max_depth,
                })
            })
            .collect()
    };
    let mut chains_by_form: BTreeMap<String, Value> = BTreeMap::new();
    let empty_shapes: HashMap<String, ShapeAgg> = HashMap::new();
    for (form, vals) in &form_depths {
        let shapes = form_shape_stats.get(form).unwrap_or(&empty_shapes);
        chains_by_form.insert(
            form_name(*form).to_string(),
            json!({
                "depth": depth_summary(vals.clone()),
                "top_shapes": top_shapes(shapes, 5),
            }),
        );
    }

    // Dedup potential classification from snapshot string-table entries.
    let mut leaf_groups: HashMap<u32, Vec<usize>> = HashMap::new();
    for (li, leaf) in leaves.iter().enumerate() {
        leaf_groups.entry(leaf.str_idx).or_default().push(li);
    }
    let mut class_nodes: BTreeMap<&'static str, Agg> = BTreeMap::new();
    let mut class_groups: BTreeMap<&'static str, Agg> = BTreeMap::new();
    let mut class_extra_nodes: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut class_extra_bytes: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut truncated_nodes: Agg = Agg::default();
    let mut untruncated_nodes: Agg = Agg::default();
    let mut truncated_groups: u64 = 0;
    let mut untruncated_groups: u64 = 0;
    for (_si, members) in &leaf_groups {
        let first_leaf = &leaves[members[0]];
        let chars = graph.strings[first_leaf.str_idx as usize].chars().count();
        let truncated = chars >= args.cap_chars;
        let total_self: u64 = members
            .iter()
            .map(|&li| leaves[li].self_bytes)
            .sum::<u64>();
        let min_self = members
            .iter()
            .map(|&li| leaves[li].self_bytes)
            .min()
            .unwrap_or(0);
        let count = members.len() as u64;
        let class = match (count > 1, truncated) {
            (true, false) => "exact_duplicate_untruncated",
            (true, true) => "possible_duplicate_truncated_unverified",
            (false, false) => "unique_singleton_untruncated",
            (false, true) => "unique_singleton_truncated_unverified",
        };
        class_nodes.entry(class).or_default().add(count, total_self);
        class_groups.entry(class).or_default().add(1, 0);
        if count > 1 {
            let extra = count - 1;
            let extra_bytes = total_self.saturating_sub(min_self);
            *class_extra_nodes.entry(class).or_default() += extra;
            *class_extra_bytes.entry(class).or_default() += extra_bytes;
        }
        if truncated {
            truncated_nodes.add(count, total_self);
            truncated_groups += 1;
        } else {
            untruncated_nodes.add(count, total_self);
            untruncated_groups += 1;
        }
    }
    let mut dedup_classes: BTreeMap<String, Value> = BTreeMap::new();
    for class in [
        "exact_duplicate_untruncated",
        "possible_duplicate_truncated_unverified",
        "unique_singleton_untruncated",
        "unique_singleton_truncated_unverified",
    ] {
        let nodes = class_nodes.get(class).cloned().unwrap_or_default();
        let groups = class_groups.get(class).cloned().unwrap_or_default();
        dedup_classes.insert(
            class.to_string(),
            json!({
                "group_count": groups.count,
                "node_count": nodes.count,
                "shallow_bytes": nodes.shallow_bytes,
                "extra_copies_upper_bound": class_extra_nodes.get(class).copied().unwrap_or(0),
                "extra_copy_shallow_bytes_upper_bound": class_extra_bytes.get(class).copied().unwrap_or(0),
            }),
        );
    }

    let direct_leaf_json = |map: &BTreeMap<String, RetainerAgg>| -> Value {
        let mut out = serde_json::Map::new();
        for (k, v) in map {
            // Key labels are sanitized node-type/edge-kind/category tokens only.
            out.insert(k.clone(), v.to_json());
        }
        Value::Object(out)
    };
    let object_roles_json = || -> Value {
        let mut out = serde_json::Map::new();
        for (k, v) in &object_roles {
            out.insert(k.clone(), v.to_json());
        }
        Value::Object(out)
    };

    let mut direct_types_json = serde_json::Map::new();
    for (t, (set, edge_count, shallow)) in &leaf_direct_types {
        direct_types_json.insert(
            t.clone(),
            json!({
                "unique_parent_count": set.len() as u64,
                "edge_count": edge_count,
                "unique_parent_shallow_bytes": shallow,
            }),
        );
    }

    let mut neighborhood_types_json = serde_json::Map::new();
    for (d, types) in &neighborhood_by_distance_type {
        let mut m = serde_json::Map::new();
        for (t, agg) in types {
            m.insert(t.clone(), agg.to_json());
        }
        neighborhood_types_json.insert(d.clone(), Value::Object(m));
    }

    let mut categories_json = serde_json::Map::new();
    for cat in ["strings", "arrays", "syntax_rows", "other"] {
        let agg = categories.get(cat).cloned().unwrap_or_default();
        let mut v = agg.to_json();
        if let Some(map) = v.as_object_mut() {
            if let Some(by_type) = category_by_node_type.get(cat) {
                let mut tm = serde_json::Map::new();
                for (t, a) in by_type {
                    tm.insert(t.clone(), a.to_json());
                }
                map.insert("by_node_type".to_string(), Value::Object(tm));
            }
        }
        categories_json.insert(cat.to_string(), v);
    }

    let mut form_json = serde_json::Map::new();
    for (k, v) in &form_stats {
        form_json.insert(k.clone(), v.clone());
    }

    let mut fragment_by_type_json = serde_json::Map::new();
    for (k, v) in &fragment_by_type {
        fragment_by_type_json.insert(k.clone(), v.to_json());
    }

    let mut node_types_json = serde_json::Map::new();
    for (k, v) in &node_type_counts {
        node_types_json.insert(k.clone(), v.to_json());
    }

    let result = json!({
        "parser": PARSER_NAME,
        "boundary_turn": args.turn,
        "snapshot_meta": {
            "node_count": n as u64,
            "edge_count": ec as u64,
            "strings_table_entries": graph.strings.len() as u64,
            "node_fields": graph.f,
            "edge_fields": graph.ef,
            "extra_native_bytes": extra_native_bytes,
            "heap_self_size_total_bytes": heap_self_total,
            "snapshot_string_cap_chars": args.cap_chars,
        },
        "heap_overview": {
            "node_type_counts_and_shallow_bytes": node_types_json,
            "edges_to_synthetic_weak_count": weak_edges_to_synthetic,
            "weak_edges_excluded_from_retention": true,
        },
        "synthetic_detection": {
            "signature_basis": "unique synthetic workload tokens only; no raw content retained in output",
            "marker_family_node_counts": marker_families,
            "leaf_string_node_count": leaves.len() as u64,
            "leaf_string_shallow_bytes": originals_self_total,
            "leaf_string_repr_by_node_type": originals_shallow.iter().map(|(k, v)| (k.clone(), v.to_json())).collect::<BTreeMap<_, _>>(),
            "leaf_truncated_node_count": leaf_truncated_count,
            "leaf_truncated_shallow_bytes": leaf_truncated_bytes,
            "content_forms": form_json,
        },
        "attribution_categories_disjoint": categories_json,
        "synthetic_attribution": {
            "leaf_strings": {
                "node_count": leaves.len() as u64,
                "shallow_bytes": originals_self_total,
                "by_content_form": form_stats,
                "by_node_type": originals_shallow.iter().map(|(k, v)| (k.clone(), v.to_json())).collect::<BTreeMap<_, _>>(),
            },
            "derived_string_fragments": {
                "node_count": fragment_total.count,
                "shallow_bytes": fragment_total.shallow_bytes,
                "by_node_type": fragment_by_type_json,
                "retains_synthetic_parent": true,
                "retention_meaning": "sliced and concatenated V8 string fragments retain their parent string",
                "dedup_potential": "unknown_snapshot_omits_slice_offsets",
            },
            "direct_retainers_of_leaf_strings": direct_leaf_json(&leaf_retainers),
            "direct_retainers_of_derived_fragments": direct_leaf_json(&frag_retainers),
            "direct_parent_node_types": direct_types_json,
            "direct_parent_object_roles": object_roles_json(),
            "leaf_direct_edges_by_category": leaf_direct_edge_categories.iter().map(|(k, v)| (k.clone(), json!({"edge_count": v})).clone()).collect::<BTreeMap<_, _>>(),
            "bounded_retention_neighborhood": {
                "max_depth": max_depth,
                "node_count": neighborhood_total.count,
                "shallow_bytes": neighborhood_total.shallow_bytes,
                "by_distance": neighborhood_by_distance.iter().map(|(k, v)| (k.clone(), v.to_json())).collect::<BTreeMap<_, _>>(),
                "by_distance_node_type": neighborhood_types_json,
                "arrays_by_distance": arrays_by_distance.iter().map(|(k, v)| (k.clone(), v.to_json())).collect::<BTreeMap<_, _>>(),
            },
            "category_scope_note": "strings=synthetic leaf string nodes with raw or marker form; syntax_rows=ANSI syntax, rendered or marker row strings plus derived slice or concatenation fragments; arrays=array nodes in bounded <=3-edge strong retention neighborhood; other=other non-string nodes in that neighborhood",
        },
        "retention_chains": {
            "method": "shortest strong-edge path from snapshot root node 0; weak edges excluded",
            "shape_format": "sanitized node types and edge kinds only; property names, paths and values omitted; repeated steps run-length compressed; long shapes truncated",
            "reachable_leaf_string_count": reachable_leaves,
            "unreachable_leaf_string_count": unreachable_leaves,
            "depth": depth_summary(depths),
            "top_chain_shapes": top_shapes(&shape_stats, 10),
            "by_content_form": chains_by_form,
        },
        "dedup_potential": {
            "snapshot_string_table_entries_with_leaf_nodes": leaf_groups.len() as u64,
            "snapshot_string_cap_chars": args.cap_chars,
            "truncated_nodes": truncated_nodes.to_json(),
            "untruncated_nodes": untruncated_nodes.to_json(),
            "truncated_group_count": truncated_groups,
            "untruncated_group_count": untruncated_groups,
            "classes": dedup_classes,
            "observed_extra_copy_shallow_bytes_upper_bound": class_extra_bytes.values().sum::<u64>(),
            "validated_memory_savings": false,
            "limitations": [
                "raw snapshot string entries are capped or truncated; long strings sharing a prefix can be conflated by the snapshot serializer",
                "truncated duplicate identity cannot be verified from the snapshot; counts are observed upper bounds only",
                "V8 owns string storage and live references cannot be evicted by the runner",
                "deduplicating strings would require engine-level representation changes and is not a shadow-copy memory saving",
                "sliced or concatenated fragments retain parent strings; their shallow bytes are not reclaimable without parent lifetime changes",
            ],
        },
        "ownership_limitations": {
            "snapshot_scope": "V8 JS heap shallow self_size of one terminal child process snapshot",
            "launcher_process_separate": true,
            "external_allocations_separate": true,
            "shared_file_backed_pages_excluded": true,
            "live_js_objects_cannot_be_evicted": true,
            "native_backing_ownership_established": false,
            "shadow_copy_is_not_memory_saving": true,
            "stop_reason_code": "native_backing_ownership_not_established",
            "stop_scope": "native JS-heap eviction not attempted; attribution and dedup-potential analysis only",
            "synthetic_workload_only": true,
            "profiling_perturbs_heap_and_is_not_timing": true,
        },
    });
    Ok(result)
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(code) => {
            let _ = writeln!(std::io::stderr(), "{}", code);
            return ExitCode::from(2);
        }
    };
    match run(&args) {
        Ok(value) => match serde_json::to_string_pretty(&value) {
            Ok(text) => {
                if writeln!(std::io::stdout(), "{}", text).is_err() {
                    return ExitCode::from(3);
                }
                ExitCode::SUCCESS
            }
            Err(_) => {
                let _ = writeln!(std::io::stderr(), "output_serialize_failed");
                ExitCode::from(3)
            }
        },
        Err(code) => {
            let _ = writeln!(std::io::stderr(), "{}", code);
            ExitCode::from(1)
        }
    }
}
