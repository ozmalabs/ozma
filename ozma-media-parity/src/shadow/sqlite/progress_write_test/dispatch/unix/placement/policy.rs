// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use std::collections::BTreeSet;

const CAPACITY: i64 = 1_000_000;
const FREE: i64 = 4096;
const LISTS: [&str; 3] = [
    "pinned_movie_work_ids",
    "required_audio_track_ids",
    "required_subtitle_track_ids",
];
fn table(opt: bool) -> &'static str {
    if opt {
        "media_optimization_policies"
    } else {
        "media_placement_policies"
    }
}

// Use an allowlist for both projections, never serialize the storage paths.
fn public(value: &Value, opt: bool) -> Result<Value> {
    let mut result = json!({});
    let fields: &[&str] = if opt {
        &[
            "source_video_codec",
            "source_width",
            "source_height",
            "target_video_codec",
            "minimum_savings_fraction",
            "minimum_mean_vmaf",
            "max_jobs_per_run",
        ]
    } else {
        &[
            "selected_series_provider_item_id",
            "pinned_movie_work_ids",
            "max_height",
            "required_audio_track_ids",
            "required_subtitle_track_ids",
            "max_bytes_per_item",
            "evict_out_of_policy",
        ]
    };
    for key in fields.iter().copied().chain([
        "policy_id",
        "principal_scope",
        "minimum_free_bytes",
        "enabled",
    ]) {
        result[key] = value.get(key).ok_or(InvalidQuery)?.clone();
    }
    Ok(result)
}

pub(super) fn list(tx: &Transaction, opt: bool) -> Result<HttpResponse> {
    let sql = format!(
        "SELECT policy_id,revision,payload FROM {} WHERE principal_scope=? ORDER BY policy_id",
        table(opt)
    );
    let mut stmt = tx.prepare(&sql)?;
    let rows = stmt
        .query_map([OWNER], |r| {
            let p = parse(&r.get::<_, String>(2)?)?;
            if p["principal_scope"] != OWNER || p["policy_id"] != r.get::<_, String>(0)? {
                return Err(InvalidQuery);
            }
            Ok(json!({"policy":public(&p,opt)?,"revision":r.get::<_,i64>(1)?}))
        })?
        .collect::<Result<Vec<_>>>()?;
    Ok(HttpResponse::json(
        200,
        &json!({"policies":rows,"principal_scope":OWNER}),
    ))
}

fn validate(body: &Value, opt: bool) -> std::result::Result<Value, &'static str> {
    let mut p = if opt {
        json!({"minimum_savings_fraction":0.25,"minimum_mean_vmaf":95.0,"max_jobs_per_run":10,"enabled":true})
    } else {
        json!({"selected_series_provider_item_id":null,"pinned_movie_work_ids":[],"required_audio_track_ids":[],"required_subtitle_track_ids":[],
            "max_height":1080,"max_bytes_per_item":100_000_000_000i64,"minimum_free_bytes":0,"enabled":true,"evict_out_of_policy":false})
    };
    let fields = if opt {
        "Optimization policy fields are invalid"
    } else {
        "Placement policy fields are invalid"
    };
    for (k, v) in body.as_object().ok_or(fields)? {
        if k == "expected_revision" {
            continue;
        }
        *p.get_mut(k).ok_or(fields)? = v.clone();
    }
    if !opt {
        let invalid = "Placement policy identities and track lists are invalid";
        if !p["selected_series_provider_item_id"].is_string() {
            return Err(invalid);
        }
        for k in LISTS {
            let set = p[k]
                .as_array()
                .ok_or(invalid)?
                .iter()
                .map(Value::as_str)
                .collect::<Option<BTreeSet<_>>>()
                .ok_or(invalid)?;
            p[k] = json!(set);
        }
    }
    let rev = &body["expected_revision"];
    if !rev.is_null() && !rev.as_i64().is_some_and(|n| n >= 1) {
        return Err("expected_revision must be a positive integer");
    }
    if opt {
        let invalid = "Optimization policy limits or enabled flag are invalid";
        let savings = p["minimum_savings_fraction"].as_f64().ok_or(invalid)?;
        let vmaf = p["minimum_mean_vmaf"].as_f64().ok_or(invalid)?;
        if !(0.0..1.0).contains(&savings)
            || !(0.0..=100.0).contains(&vmaf)
            || !p["max_jobs_per_run"]
                .as_i64()
                .is_some_and(|n| (1..=100).contains(&n))
            || !p["enabled"].is_boolean()
        {
            return Err(invalid);
        }
        p["minimum_savings_fraction"] = json!(savings);
        p["minimum_mean_vmaf"] = json!(vmaf);
        p["minimum_free_bytes"] = json!(FREE);
        p["capacity_bytes"] = json!(CAPACITY);
        p["source_video_codec"] = json!("h264");
        p["source_width"] = json!(1920);
        p["source_height"] = json!(1080);
        p["target_video_codec"] = json!("av1");
    } else if !p["enabled"].is_boolean()
        || !p["evict_out_of_policy"].is_boolean()
        || ["max_height", "max_bytes_per_item", "minimum_free_bytes"]
            .iter()
            .any(|k| !p[*k].is_i64())
    {
        return Err("Placement policy limits or enabled flag are invalid");
    }
    Ok(p)
}

fn capacity(tx: &Transaction, dest: &str) -> Result<bool> {
    let used:i64=tx.query_row("SELECT
        (SELECT coalesce(sum(reserved_bytes),0) FROM media_placement_reservations WHERE destination_root=?1)+
        (SELECT coalesce(sum(reserved_bytes),0) FROM media_optimization_reservations WHERE destination_root=?1)+
        coalesce((SELECT unmanaged_bytes FROM media_placement_inventory WHERE destination_root=?1),0)",[dest],|r|r.get(0))?;
    if used > CAPACITY - FREE {
        return Ok(false);
    }
    tx.execute("INSERT INTO media_placement_capacity(destination_root,capacity_bytes,minimum_free_bytes,updated_at) VALUES(?,?,?,?)
        ON CONFLICT(destination_root) DO UPDATE SET capacity_bytes=excluded.capacity_bytes,minimum_free_bytes=excluded.minimum_free_bytes,updated_at=excluded.updated_at",
        params![dest,CAPACITY,FREE,NOW])?;
    Ok(true)
}

pub(super) fn put(
    tx: &Transaction,
    root: &Path,
    opt: bool,
    id: &str,
    bytes: &[u8],
) -> Result<HttpResponse> {
    if id.is_empty()
        || id.len() > 128
        || matches!(id, "." | "..")
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Ok(detail(422, "policy_id is invalid"));
    }
    let Ok(body) = serde_json::from_slice::<Value>(bytes) else {
        return Ok(detail(400, "Request body must be valid JSON"));
    };
    let mut p = match validate(&body, opt) {
        Ok(p) => p,
        Err(msg) => return Ok(detail(422, msg)),
    };
    let subject = if opt { "Optimization" } else { "Placement" };
    if !directory(root)? || !root.join("configured").is_file() {
        return Ok(detail(503, &format!("{subject} storage is not configured")));
    }
    for dir in ["destination", "staging", "source"] {
        match directory(&root.join(dir)) {
            Ok(true) => (),
            Ok(false) => return Ok(detail(422, "Placement storage root is unavailable.")),
            Err(_) => {
                return Ok(detail(
                    422,
                    "Placement storage roots must be real directories.",
                ))
            }
        }
    }
    let destination = root.join("destination");
    p["destination_root"] = json!(destination);
    p["staging_root"] = json!(root.join("staging"));
    p["policy_id"] = json!(id);
    p["principal_scope"] = json!(OWNER);
    if opt {
        p["allowed_source_roots"] = json!([root.join("source")]);
    } else {
        let free = p["minimum_free_bytes"].as_i64().ok_or(InvalidQuery)?;
        if free == 0 {
            p["minimum_free_bytes"] = json!(FREE);
        }
        if free >= CAPACITY {
            return Ok(detail(
                422,
                "Policy free-space reserve must be below configured capacity.",
            ));
        }
        if p["selected_series_provider_item_id"]
            .as_str()
            .ok_or(InvalidQuery)?
            .trim()
            .is_empty()
        {
            return Ok(detail(
                422,
                "Placement policy requires a viewer scope and selected series.",
            ));
        }
        if free < 0
            || p["max_height"].as_i64().ok_or(InvalidQuery)? <= 0
            || p["max_bytes_per_item"].as_i64().ok_or(InvalidQuery)? <= 0
        {
            return Ok(detail(422, "Placement policy resource limits are invalid."));
        }
        for key in LISTS {
            if p[key]
                .as_array()
                .ok_or(InvalidQuery)?
                .iter()
                .any(|v| v.as_str().unwrap_or_default().trim().is_empty())
            {
                return Ok(detail(
                    422,
                    "Placement policy identities and track IDs cannot be empty.",
                ));
            }
        }
    }
    if !capacity(tx, destination.to_str().ok_or(InvalidQuery)?)? {
        return Ok(detail(
            409,
            "New placement capacity is below existing reservations.",
        ));
    }
    let table = table(opt);
    let current: Option<i64> = tx
        .query_row(
            &format!("SELECT revision FROM {table} WHERE principal_scope=? AND policy_id=?"),
            params![OWNER, id],
            |r| r.get(0),
        )
        .optional()?;
    if body["expected_revision"].as_i64() != current {
        return Ok(detail(
            409,
            &format!("{subject} policy changed or is unavailable."),
        ));
    }
    let revision = current.unwrap_or(0).checked_add(1).ok_or(InvalidQuery)?;
    let sql=format!("INSERT INTO {table}(principal_scope,policy_id,revision,updated_at,payload) VALUES(?,?,?,?,?)
        ON CONFLICT(principal_scope,policy_id) DO UPDATE SET revision=excluded.revision,updated_at=excluded.updated_at,payload=excluded.payload
        WHERE revision=?");
    if tx.execute(
        &sql,
        params![OWNER, id, revision, NOW, compact(p.clone()), current],
    )? != 1
    {
        return Err(InvalidQuery);
    }
    Ok(HttpResponse::json(
        200,
        &json!({"policy":public(&p,opt)?,"revision":revision,"principal_scope":OWNER}),
    ))
}
