use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, env, fs, path::Path, process::ExitCode};

const ARMS: [&str; 6] = ["A1", "A2", "D1", "D2", "B1", "B2"];
const QUOTED: &str = "markers_outside_direct_roles";
const CHECKS: [&str; 12] = [
    "all_ok",
    "all_required_ok",
    "indices_zero_based_sequential",
    "input_tokens_match_fixture_usage_formula",
    "messages_arrays_present",
    "no_missing_evidence",
    "request_bytes_match_timeline",
    "request_count_matches_http_count",
    "request_count_matches_timeline",
    "response_bytes_match_unchanged_formula",
    "response_generated_and_delivered",
    "turns_match_timeline",
];

macro_rules! record {
    ($name:ident { $($key:ident: $ty:ty),+ $(,)? }) => {
        #[derive(Deserialize, Serialize, PartialEq, Clone)]
        #[serde(deny_unknown_fields)]
        struct $name { $($key: $ty),+ }
    };
}
record!(Context { arm: String, requests: Vec<Request>, schema: usize });
record!(Request {
    ambiguous: Vec<String>, content_type_counts: Types, excluded_system_marker_count: usize,
    index: usize, input_tokens: usize, kind: String, message_count: usize, messages: Vec<Message>,
    missing: Vec<String>, ok: bool, prompt_marker_count: usize, quoted_prompt_marker_count: usize,
    quoted_reply_marker_count: usize, raw_only_marker_count: usize, reply_marker_count: usize,
    request_bytes: usize, role_marker_conflict_count: usize, system_present: bool, turn: usize,
});
record!(Types { text: u32 });
record!(Message {
    content_chars: u32, content_types: Types, direct_prompt_ids: Vec<usize>, direct_reply_ids: Vec<usize>,
    prompt_ids: Vec<usize>, quoted_prompt_ids: Vec<usize>, quoted_reply_ids: Vec<usize>,
    reply_ids: Vec<usize>, role: String, role_marker_conflict: bool,
});

fn parse_context(bytes: &[u8]) -> Result<(Context, Value), &'static str> {
    // Deserialize directly first so duplicate fields are rejected before Value
    // can collapse them. Serde structs also accept positional arrays; require
    // the original JSON to have exactly the typed object's shape at every depth.
    let c: Context = serde_json::from_slice(bytes).map_err(|_| "context schema")?;
    let raw: Value = serde_json::from_slice(bytes).map_err(|_| "context schema")?;
    if raw != serde_json::to_value(&c).map_err(|_| "context schema")? {
        return Err("context schema");
    }
    Ok((c, raw))
}

fn digest(raw: &Value) -> String {
    // serde_json's default Value maps sort keys recursively, as in json.dumps(sort_keys=True).
    // All string values have already been restricted to fixed ASCII labels.
    let compact = serde_json::to_string(raw).unwrap();
    let canonical = compact.replace(',', ", ").replace(':', ": ");
    format!("{:x}", Sha256::digest(canonical))
}

fn partition(ids: &[usize], direct: &[usize], quoted: &[usize], expected_role: bool) -> bool {
    if expected_role {
        direct == ids && quoted.is_empty()
    } else {
        direct.is_empty() && quoted == ids
    }
}

impl Request {
    fn valid(&self, i: usize, t: &Value) -> bool {
        let mut chars = 0u64;
        let mut texts = 0u64;
        let (mut p, mut r, mut qp, mut qr, mut conflicts) = (0, 0, 0, 0, 0);
        let mut current = false;
        for m in &self.messages {
            let conflict = !m.quoted_prompt_ids.is_empty() || !m.quoted_reply_ids.is_empty();
            if !matches!(m.role.as_str(), "user" | "assistant" | "other")
                || !partition(
                    &m.prompt_ids,
                    &m.direct_prompt_ids,
                    &m.quoted_prompt_ids,
                    m.role == "user",
                )
                || !partition(
                    &m.reply_ids,
                    &m.direct_reply_ids,
                    &m.quoted_reply_ids,
                    m.role == "assistant",
                )
                || m.role_marker_conflict != conflict
                || m.content_types.text == 0
                || m.content_chars == 0
                || m.prompt_ids.iter().any(|&id| id > self.turn)
                || m.reply_ids.iter().any(|&id| id >= self.turn)
            {
                return false;
            }
            current |= m.direct_prompt_ids.contains(&self.turn);
            chars += u64::from(m.content_chars);
            texts += u64::from(m.content_types.text);
            p += m.prompt_ids.len();
            r += m.reply_ids.len();
            qp += m.quoted_prompt_ids.len();
            qr += m.quoted_reply_ids.len();
            conflicts += usize::from(conflict);
        }
        self.index == i
            && self.turn < 650
            && t["last_turn"] == self.turn
            && self.kind == "messages"
            && t["request_bytes"] == self.request_bytes
            && chars <= self.request_bytes as u64
            && self.input_tokens == (self.request_bytes / 4).max(1)
            && self.system_present
            && self.ok
            && self.missing.is_empty()
            && current
            && self.raw_only_marker_count == 0
            && self.excluded_system_marker_count == 0
            && self.message_count == self.messages.len()
            && u64::from(self.content_type_counts.text) == texts
            && (p, r, qp, qr, conflicts)
                == (
                    self.prompt_marker_count,
                    self.reply_marker_count,
                    self.quoted_prompt_marker_count,
                    self.quoted_reply_marker_count,
                    self.role_marker_conflict_count,
                )
            && if conflicts == 0 {
                self.ambiguous.is_empty()
            } else {
                self.ambiguous == [QUOTED]
            }
    }
}

// The observer emits UTC milliseconds. With this fixed format lexical order
// is chronological, including across day boundaries.
fn valid_timestamp(s: &str) -> bool {
    const FORMAT: &[u8] = b"0000-00-00T00:00:00.000Z";
    if s.len() != FORMAT.len()
        || !s.bytes().zip(FORMAT).all(|(b, &f)| match f {
            b'0' => b.is_ascii_digit(),
            _ => b == f,
        })
    {
        return false;
    }
    let year = s[..4].parse::<u32>().unwrap();
    let pair = |i: usize| s[i..i + 2].parse::<u32>().unwrap();
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match pair(5) {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return false,
    };
    year > 0 && (1..=days).contains(&pair(8)) && pair(11) < 24 && pair(14) < 60 && pair(17) < 60
}

fn valid_report(arm: &str, report: &mut Value) -> bool {
    if report["arm"] != arm {
        return false;
    }
    if arm.starts_with('D') {
        if report["j14_arm"] != arm
            || report["j14_policy"] != "default"
            || report["node_options"] != json!([])
        {
            return false;
        }
        // Use the shared validator's policy-only input after checking J14 identity.
        report["arm"] = json!("default");
        for key in ["j13_arm", "j13_arm_order", "j13_policy"] {
            report.as_object_mut().unwrap().remove(key);
        }
    } else if report["j13_arm"] != arm {
        return false;
    }
    let rows = &report["rows"];
    let timeline = &report["provider_request_timeline"];
    if rows.as_array().map(Vec::len) != Some(650)
        || timeline.as_array().map(Vec::len) != Some(651)
        || report["lines_per_response"] != 1000
        || report["max_prompt_tokens_env"] != 1_000_000
        || report["observed_output_markers"] != 650
        || report["visible_markers_checked"] != 650
        || report["missing_marker_count"] != 0
        || report["missing_markers"] != json!([])
        || report["missing_markers_after_compaction"] != json!([])
        || [
            "request_markers_in_provider_bodies",
            "response_markers_in_server_responses",
            "visible_marker_checks_ok",
            "all_visible_markers_seen",
        ]
        .iter()
        .any(|&k| report[k] != true)
        || report["observer_sidecar_schema"] != 1
        || CHECKS.iter().any(|&k| report["observer_checks"][k] != true)
    {
        return false;
    }
    let mut i = 0;
    let mut previous_finish = "";
    for turn in 0..650usize {
        let row = &rows[turn];
        let n = if row[8] == 1 { 2 } else { 1 };
        if row[7] != 0 || row[6] != n || row[14] != i + n {
            return false;
        }
        for j in i..i + n {
            let t = &timeline[j];
            let (Some(start), Some(finish)) = (
                t["timestamp_utc"].as_str(),
                t["response_finished_utc"].as_str(),
            ) else {
                return false;
            };
            if !valid_timestamp(start)
                || !valid_timestamp(finish)
                || start < previous_finish
                || finish < start
                || t["last_turn"] != turn
                || t["response_bytes"] != 49056 + 1000 * turn.to_string().len()
                || t["request_marker"] != row[4]
                || t["response_marker"] != row[11]
            {
                return false;
            }
            previous_finish = finish;
        }
        i += n;
        let completion = &timeline[i - 1];
        if row[10] != completion["timestamp_utc"] || row[13] != completion["response_finished_utc"]
        {
            return false;
        }
    }
    i == 651 && ozma_j13_compare::report_schema_errors(report).is_empty()
}

fn load(root: &Path, arm: &str) -> Result<Context, &'static str> {
    let read = |file: &str| fs::read(root.join(arm).join(file)).map_err(|_| "unreadable evidence");
    let mut report: Value =
        serde_json::from_slice(&read("report.json")?).map_err(|_| "report JSON")?;
    if !valid_report(arm, &mut report) {
        return Err("report validation");
    }
    let (c, raw) = parse_context(&read("context.json")?)?;
    if c.arm != arm
        || c.schema != 1
        || c.requests.len() != 651
        || !c
            .requests
            .iter()
            .enumerate()
            .all(|(i, q)| q.valid(i, &report["provider_request_timeline"][i]))
    {
        return Err("context validation");
    }
    let ambiguous = c
        .requests
        .iter()
        .filter(|q| !q.ambiguous.is_empty())
        .count();
    let texts: u64 = c
        .requests
        .iter()
        .map(|q| u64::from(q.content_type_counts.text))
        .sum();
    if report["observer_request_summary"]
        != json!({"arm":arm,"request_count":651,"ok_count":651,"not_ok_count":0,"missing_codes":[],"missing_request_count":0,"content_type_counts":{"text":texts},"ambiguous_request_count":ambiguous,"ambiguous_codes":if ambiguous>0 {vec![QUOTED]} else {vec![]}})
        || report["observer_sidecar_sha256"] != digest(&raw)
    {
        return Err("observer summary or digest");
    }
    Ok(c)
}

fn projection(q: &Request) -> impl Iterator<Item = (&str, &[usize], &[usize])> {
    q.messages.iter().map(|m| {
        (
            m.role.as_str(),
            m.prompt_ids.as_slice(),
            m.reply_ids.as_slice(),
        )
    })
}

fn markers(a: &Request, b: &Request, prompt: bool) -> Value {
    let ids = |q: &Request| {
        q.messages
            .iter()
            .flat_map(|m| if prompt { &m.prompt_ids } else { &m.reply_ids })
            .copied()
            .collect::<Vec<_>>()
    };
    let (l, r) = (ids(a), ids(b));
    let mut left_only = vec![];
    let mut right_only = vec![];
    let mut repeated = vec![];
    for id in l.iter().chain(&r).copied().collect::<BTreeSet<_>>() {
        let (x, y) = (
            l.iter().filter(|&&i| i == id).count(),
            r.iter().filter(|&&i| i == id).count(),
        );
        if x == 0 {
            right_only.push(id);
        }
        if y == 0 {
            left_only.push(id);
        }
        if x > 1 || y > 1 {
            repeated.push(json!({"id":id,"counts":[x,y]}));
        }
    }
    let shared = |x: &[usize], y: &[usize]| {
        x.iter()
            .copied()
            .filter(|i| y.contains(i))
            .collect::<Vec<_>>()
    };
    json!({"left_only":left_only,"right_only":right_only,"repeated":repeated,
        "ordered_ids_equal":l==r,"shared_sequence_equal":shared(&l,&r)==shared(&r,&l)})
}

fn location(q: &Request) -> Value {
    json!({"index":q.index,"turn":q.turn})
}

fn compare(left: &Context, right: &Context) -> Value {
    let mut differences = vec![];
    let mut turns = BTreeSet::new();
    let mut projected = BTreeSet::new();
    let mut full_returns = vec![];
    let mut projection_returns = vec![];
    let (mut full_gap, mut marker_gap) = (false, false);
    for (a, b) in left.requests.iter().zip(&right.requests) {
        let exact = a == b;
        let same = exact || (a.turn == b.turn && projection(a).eq(projection(b)));
        if full_gap && exact {
            full_returns.push(location(a));
        }
        if marker_gap && same {
            projection_returns.push(location(a));
        }
        full_gap = !exact;
        marker_gap = !same;
        if exact {
            continue;
        }
        turns.extend([a.turn, b.turn]);
        if !same {
            projected.extend([a.turn, b.turn]);
        }
        let roles_equal = a
            .messages
            .iter()
            .map(|m| &m.role)
            .eq(b.messages.iter().map(|m| &m.role));
        let ids_equal = projection(a)
            .map(|(_, p, r)| (p, r))
            .eq(projection(b).map(|(_, p, r)| (p, r)));
        differences.push(json!({"index":a.index,"turns":[a.turn,b.turn],"request_bytes":[a.request_bytes,b.request_bytes],
            "input_tokens":[a.input_tokens,b.input_tokens],"message_counts":[a.message_count,b.message_count],
            "projection_equal":same,"role_sequence_equal":roles_equal,"ordered_message_ids_equal":ids_equal,
            "prompt":markers(a,b,true),"reply":markers(a,b,false),"observer_ambiguity":[a.ambiguous,b.ambiguous],
            "quoted_prompt_counts":[a.quoted_prompt_marker_count,b.quoted_prompt_marker_count],
            "quoted_reply_counts":[a.quoted_reply_marker_count,b.quoted_reply_marker_count]}));
    }
    json!({"left":left.arm,"right":right.arm,"exact_records_equal":turns.is_empty(),"projection_equal":projected.is_empty(),
        "differing_turns":turns,"projection_differing_turns":projected,"differing_requests":differences,
        "full_reconvergence":full_returns,"projection_reconvergence":projection_returns,
        "final_record_equal":!full_gap,"final_projection_equal":!marker_gap})
}

fn analyze(runs: &[Context]) -> Value {
    let mut pairs = vec![];
    for i in 0..4 {
        for j in i + 1..4 {
            pairs.push(compare(&runs[i], &runs[j]));
        }
    }
    let summaries: Vec<_> = runs.iter().map(|c| {
        let flagged: Vec<_> = c.requests.iter().filter(|q| !q.ambiguous.is_empty()).collect();
        json!({"arm":c.arm,"requests":c.requests.len(),"ambiguous_requests":flagged.len(),
            "first_ambiguous":flagged.first().map(|q| location(q)),"last_ambiguous":flagged.last().map(|q| location(q)),
            "ambiguity_codes":flagged.first().map(|q| &q.ambiguous)})
    }).collect();
    json!({"status":"valid","schema":1,"default_independent_runs":4,"new_default_runs":2,"default_pair_count":pairs.len(),
        "runs":summaries,"default_pairs":pairs,"descriptive_control_runs":2,"descriptive_control_pair":compare(&runs[4],&runs[5]),
        "scope":"Observed context metadata only. Pairs share runs. No population, causal, semantic equivalence or performance claims."})
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() != 2 {
        eprintln!("usage: ozma-j14-repeatability J13_RESULTS J14_RESULTS");
        return ExitCode::from(2);
    }
    let mut runs = Vec::new();
    for arm in ARMS {
        match load(Path::new(&args[usize::from(arm.starts_with('D'))]), arm) {
            Ok(c) => runs.push(c),
            Err(reason) => {
                println!("{}", json!({"status":"invalid","arm":arm,"error":reason}));
                return ExitCode::FAILURE;
            }
        }
    }
    println!("{}", serde_json::to_string_pretty(&analyze(&runs)).unwrap());
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests;
