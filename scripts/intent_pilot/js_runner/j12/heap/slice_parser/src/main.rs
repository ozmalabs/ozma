use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Write};
use std::process::ExitCode;

const PARSER_NAME: &str = "j12-slice-metrics-v1";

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

fn find(fields: &[String], name: &str) -> Result<usize, &'static str> {
    fields
        .iter()
        .position(|f| f == name)
        .ok_or("missing_field")
}

fn names(v: &Value) -> Result<Vec<String>, &'static str> {
    let arr = v.as_array().ok_or("type_vocab_not_array")?;
    if let Some(inner) = arr.first().and_then(|x| x.as_array()) {
        let mut out = Vec::new();
        for item in inner {
            let s = item.as_str().ok_or("type_vocab_item")?;
            out.push(sanitize(s));
        }
        return Ok(out);
    }
    let mut out = Vec::new();
    for item in arr {
        let s = item.as_str().ok_or("type_vocab_item")?;
        out.push(sanitize(s));
    }
    Ok(out)
}

fn sanitize(s: &str) -> String {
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

fn parse_args() -> Result<(String, Option<u32>), &'static str> {
    let mut snapshot = None;
    let mut turn = None;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--snapshot" => snapshot = it.next(),
            "--turn" => turn = it.next().and_then(|v| v.parse::<u32>().ok()),
            _ => return Err("unknown_argument"),
        }
    }
    Ok((snapshot.ok_or("missing_snapshot")?, turn))
}

fn run(snapshot: &str, turn: Option<u32>) -> Result<Value, &'static str> {
    let file = File::open(snapshot).map_err(|_| "snapshot_open_failed")?;
    let raw: SnapshotFile =
        serde_json::from_reader(BufReader::with_capacity(1024 * 1024, file))
            .map_err(|_| "snapshot_json_parse_failed")?;
    let nf = &raw.snapshot.meta.node_fields;
    let ef = &raw.snapshot.meta.edge_fields;
    let f = nf.len();
    let ef_len = ef.len();
    if f == 0 || ef_len == 0 {
        return Err("empty_schema");
    }
    let tidx = find(nf, "type")?;
    let nidx = find(nf, "name")?;
    let sidx = find(nf, "self_size")?;
    let ecidx = find(nf, "edge_count")?;
    let etidx = find(ef, "type")?;
    let enidx = find(ef, "name_or_index")?;
    let eidx = find(ef, "to_node")?;
    let n = raw.snapshot.node_count as usize;
    let ec = raw.snapshot.edge_count as usize;
    if n == 0 || raw.nodes.len() != n * f || raw.edges.len() != ec * ef_len {
        return Err("length_mismatch");
    }
    let type_names = names(raw.snapshot.meta.node_types.first().ok_or("missing_node_types")?)?;
    let edge_names = names(raw.snapshot.meta.edge_types.first().ok_or("missing_edge_types")?)?;
    if type_names.is_empty() || edge_names.is_empty() {
        return Err("empty_type_vocab");
    }
    let mut node_type = Vec::with_capacity(n);
    let mut node_name = Vec::with_capacity(n);
    let mut node_self = Vec::with_capacity(n);
    let mut node_ec = Vec::with_capacity(n);
    let mut edge_start = Vec::with_capacity(n + 1);
    let mut acc = 0usize;
    let mut type_stats: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut heap_self_total = 0u64;
    for i in 0..n {
        let base = i * f;
        let ti = raw.nodes[base + tidx] as usize;
        let ni = raw.nodes[base + nidx] as usize;
        if ti >= type_names.len() || ni >= raw.strings.len() {
            return Err("node_index_out_of_range");
        }
        let self_size = raw.nodes[base + sidx];
        let edge_count = raw.nodes[base + ecidx] as usize;
        node_type.push(ti as u16);
        node_name.push(ni as u32);
        node_self.push(self_size);
        node_ec.push(edge_count as u32);
        edge_start.push(acc);
        acc = acc.checked_add(edge_count).ok_or("edge_count_overflow")?;
        heap_self_total = heap_self_total.saturating_add(self_size);
        let e = type_stats.entry(type_names[ti].clone()).or_insert((0, 0));
        e.0 += 1;
        e.1 = e.1.saturating_add(self_size);
    }
    if acc != ec {
        return Err("edge_count_sum_mismatch");
    }
    edge_start.push(ec);
    let type_of = |i: usize| type_names[node_type[i] as usize].as_str();
    let edge_at = |node: usize, k: usize| -> (usize, u64, usize) {
        let base = edge_start[node] * ef_len + k * ef_len;
        let et = raw.edges[base + etidx] as usize;
        let ni = raw.edges[base + enidx];
        let to = (raw.edges[base + eidx] as usize) / f;
        (et, ni, to)
    };
    let edge_kind = |et: usize| edge_names.get(et).map(|s| s.as_str()).unwrap_or("unknown");
    let edge_label = |ni: u64| raw.strings.get(ni as usize).map(|s| s.as_str()).unwrap_or("");
    let is_slice_parent_edge = |source: usize, et: usize, ni: u64| -> bool {
        type_of(source) == "sliced string" && edge_kind(et) == "internal" && edge_label(ni) == "parent"
    };

    let mut sliced_nodes: Vec<usize> = Vec::new();
    for i in 0..n {
        if type_of(i) == "sliced string" {
            sliced_nodes.push(i);
        }
    }
    let mut parent_edges = 0u64;
    let mut parent_targets: Vec<usize> = Vec::new();
    let mut parent_to_slice_count: BTreeMap<usize, u64> = BTreeMap::new();
    let mut parent_large_slices = 0u64;
    for &s in &sliced_nodes {
        for k in 0..node_ec[s] as usize {
            let (et, ni, to) = edge_at(s, k);
            if to >= n {
                return Err("edge_target_out_of_range");
            }
            if is_slice_parent_edge(s, et, ni) {
                parent_edges += 1;
                parent_targets.push(to);
                *parent_to_slice_count.entry(to).or_insert(0) += 1;
                if node_self[to] >= 1024 {
                    parent_large_slices += 1;
                }
            }
        }
    }
    let mut parent_set = vec![false; n];
    for &p in &parent_targets {
        parent_set[p] = true;
    }
    let parent_unique: Vec<usize> = parent_targets
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let parent_shallow: u64 = parent_unique.iter().map(|&p| node_self[p]).sum();
    let parent_large_unique: Vec<usize> = parent_unique
        .iter()
        .copied()
        .filter(|&p| node_self[p] >= 1024)
        .collect();
    let parent_large_shallow: u64 = parent_large_unique.iter().map(|&p| node_self[p]).sum();

    // Mark parents that have a strong incoming edge other than a sliced-string parent edge.
    let mut has_non_slice_incoming = vec![false; n];
    for i in 0..n {
        for k in 0..node_ec[i] as usize {
            let (et, ni, to) = edge_at(i, k);
            if to >= n {
                return Err("edge_target_out_of_range");
            }
            if !parent_set[to] {
                continue;
            }
            if edge_kind(et) == "weak" {
                continue;
            }
            if is_slice_parent_edge(i, et, ni) {
                continue;
            }
            has_non_slice_incoming[to] = true;
        }
    }
    let no_other_incoming: Vec<usize> = parent_unique
        .iter()
        .copied()
        .filter(|&p| !has_non_slice_incoming[p])
        .collect();

    let reachable = |skip_slice_parent_edges: bool| -> Vec<bool> {
        let mut vis = vec![false; n];
        let mut q: Vec<u32> = Vec::with_capacity(n);
        vis[0] = true;
        q.push(0);
        let mut head = 0usize;
        while head < q.len() {
            let u = q[head] as usize;
            head += 1;
            for k in 0..node_ec[u] as usize {
                let (et, ni, to) = edge_at(u, k);
                if to >= n {
                    continue;
                }
                if edge_kind(et) == "weak" {
                    continue;
                }
                if skip_slice_parent_edges && is_slice_parent_edge(u, et, ni) {
                    continue;
                }
                if !vis[to] {
                    vis[to] = true;
                    q.push(to as u32);
                }
            }
        }
        vis
    };
    let reach_all = reachable(false);
    let reach_without_slice_parent = reachable(true);
    let mut parent_not_reachable = Vec::new();
    let mut only_slice_retained = Vec::new();
    let mut non_slice_reachable = Vec::new();
    for &p in &parent_unique {
        if !reach_all[p] {
            parent_not_reachable.push(p);
        }
        if reach_without_slice_parent[p] {
            non_slice_reachable.push(p);
        } else if reach_all[p] {
            only_slice_retained.push(p);
        }
    }
    let sum_self = |v: &[usize]| -> (u64, u64) {
        (v.len() as u64, v.iter().map(|&p| node_self[p]).sum::<u64>())
    };
    let (only_cnt, only_bytes) = sum_self(&only_slice_retained);
    let (non_only_cnt, non_only_bytes) = sum_self(&non_slice_reachable);
    let (no_in_cnt, no_in_bytes) = sum_self(&no_other_incoming);
    let (unreach_cnt, unreach_bytes) = sum_self(&parent_not_reachable);
    let mut parent_type_stats: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for &p in &parent_unique {
        let e = parent_type_stats
            .entry(type_of(p).to_string())
            .or_insert((0, 0));
        e.0 += 1;
        e.1 = e.1.saturating_add(node_self[p]);
    }
    let slice_shallow: u64 = sliced_nodes.iter().map(|&i| node_self[i]).sum();
    let mut type_counts_json = serde_json::Map::new();
    for (k, (c, b)) in &type_stats {
        if k == "string" || k == "sliced string" || k == "concatenated string" {
            type_counts_json.insert(k.clone(), json!({"node_count": c, "shallow_bytes": b}));
        }
    }
    let parent_types_json = parent_type_stats
        .iter()
        .map(|(k, (c, b))| (k.clone(), json!({"node_count": c, "shallow_bytes": b})))
        .collect::<BTreeMap<_, _>>();
    let mut out = json!({
        "parser": PARSER_NAME,
        "node_count": n as u64,
        "edge_count": ec as u64,
        "heap_self_size_total_bytes": heap_self_total,
        "extra_native_bytes": raw.snapshot.extra_native_bytes.unwrap_or(0),
        "string_types": type_counts_json,
        "sliced_string_nodes": sliced_nodes.len() as u64,
        "sliced_string_shallow_bytes": slice_shallow,
        "sliced_parent_edge_count": parent_edges,
        "sliced_parent_unique_count": parent_unique.len() as u64,
        "sliced_parent_shallow_bytes": parent_shallow,
        "sliced_parent_by_node_type": parent_types_json,
        "sliced_nodes_with_parent_self_size_ge_1024": parent_large_slices,
        "sliced_parent_large_unique_count": parent_large_unique.len() as u64,
        "sliced_parent_large_shallow_bytes": parent_large_shallow,
        "sliced_parent_without_other_strong_incoming_count": no_in_cnt,
        "sliced_parent_without_other_strong_incoming_shallow_bytes": no_in_bytes,
        "sliced_parent_only_retained_by_slice_edges_count": only_cnt,
        "sliced_parent_only_retained_by_slice_edges_shallow_bytes": only_bytes,
        "sliced_parent_reachable_without_slice_parent_edges_count": non_only_cnt,
        "sliced_parent_reachable_without_slice_parent_edges_shallow_bytes": non_only_bytes,
        "sliced_parent_not_root_reachable_count": unreach_cnt,
        "sliced_parent_not_root_reachable_shallow_bytes": unreach_bytes,
        "retention_method": "strong-edge root reachability with and without sliced-string internal parent edges; weak edges excluded",
    });
    if let Some(t) = turn {
        if let Some(obj) = out.as_object_mut() {
            obj.insert("boundary_turn".to_string(), json!(t));
        }
    }
    Ok(out)
}

fn main() -> ExitCode {
    let (snapshot, turn) = match parse_args() {
        Ok(v) => v,
        Err(code) => {
            let _ = writeln!(std::io::stderr(), "{}", code);
            return ExitCode::from(2);
        }
    };
    match run(&snapshot, turn) {
        Ok(v) => match serde_json::to_string_pretty(&v) {
            Ok(text) => {
                let _ = writeln!(std::io::stdout(), "{}", text);
                ExitCode::SUCCESS
            }
            Err(_) => ExitCode::from(3),
        },
        Err(code) => {
            let _ = writeln!(std::io::stderr(), "{}", code);
            ExitCode::from(1)
        }
    }
}
