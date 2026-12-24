// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Fake router and Seerr inputs are shared with Python, never HTTP responses.
use super::*;
use crate::shadow::{authorize_delivery_offer, sqlite::authorization, ShadowViewerBinding};

fn record(worker: &Writer, call: Value) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(worker.root.join(TRACE))
        .map_err(|_| InvalidQuery)?;
    writeln!(f, "{call}").map_err(|_| InvalidQuery)
}

pub(super) fn get(worker: &Writer, route: &str, query: &str) -> Result<HttpResponse> {
    let raw = fs::read_to_string(worker.root.join(FAKE)).map_err(|_| InvalidQuery)?;
    let data = crate::wire::strict_parse(&raw).map_err(|_| InvalidQuery)?;
    if route == SEERR {
        return discovery(worker, &data, query);
    }
    if data["router"] == "absent" {
        return Ok(detail(503, "Media router is not configured"));
    }
    if route == HEALTH {
        record(worker, json!(["health"]))?;
        let h = &data["health"];
        if h.is_null() {
            return Ok(detail(502, "Media provider health check failed"));
        }
        let provider = |name: &str| json!({"ok":h[name]["ok"].as_bool()});
        return Ok(HttpResponse::json(
            200,
            &json!({"enabled":h["enabled"].as_bool().unwrap_or(false),
            "kodi_enabled":h["kodi_enabled"].as_bool().unwrap_or(false),"jellyfin_enabled":h["jellyfin_enabled"].as_bool().unwrap_or(false),
            "kodi":provider("kodi"),"jellyfin":provider("jellyfin")}),
        ));
    }
    if data.get("router_user").is_some_and(|user| user != USER) {
        return Ok(detail(
            403,
            "Media router is not bound to this authenticated user",
        ));
    }
    if data["router"] != "enabled" {
        return Ok(detail(503, "Media providers are not configured"));
    }
    let q = param(query, "query").unwrap_or_default();
    let q = q.trim();
    let kind = param(query, "kind").unwrap_or_else(|| "auto".into());
    if !(1..=200).contains(&q.chars().count()) {
        return Ok(detail(422, "query must contain 1 to 200 characters"));
    }
    if !matches!(kind.as_str(), "auto" | "movie" | "series" | "episode") {
        return Ok(detail(422, "kind must be auto, movie, series, or episode"));
    }
    record(worker, json!(["search", q, kind, 10]))?;
    if data["items"].is_null() {
        return Ok(detail(502, "Media search failed"));
    }
    let mut items = Vec::new();
    for row in data["items"]
        .as_array()
        .ok_or(InvalidQuery)?
        .iter()
        .filter(|r| kind == "auto" || r["kind"] == kind)
        .take(10)
    {
        let mut item = json!({"id":row["id"],"title":row["title"],"year":row["year"],"kind":row["kind"],"source":row["source"],
            "show_title":row["show_title"],"season":row["season"],"episode":row["episode"],
            "evidence":{"identity":{"level":"provider_reported","provider":row["source"],"provider_item_id":row["id"]}}});
        if let Some(e) = row.get("match_evidence") {
            if e != &json!({"level":"exact"}) {
                return Err(InvalidQuery);
            }
            item["evidence"]["query_match"] = e.clone();
        }
        items.push(item);
    }
    let unavailable = data["unavailable"].as_array().ok_or(InvalidQuery)?;
    if unavailable
        .iter()
        .any(|p| !matches!(p.as_str(), Some("kodi" | "jellyfin")))
    {
        return Err(InvalidQuery);
    }
    Ok(HttpResponse::json(
        200,
        &json!({"items":items,"query":q,"kind":kind,"complete":unavailable.is_empty(),"unavailable_providers":unavailable}),
    ))
}

fn normalized(title: &str) -> String {
    let text = title.trim().to_lowercase();
    let stripped = match text.split_once(char::is_whitespace) {
        Some(("the" | "a" | "an", rest)) => rest,
        _ => &text,
    };
    stripped
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn search_path(title: &str) -> String {
    use std::fmt::Write;
    let mut path = String::from("/search?query=");
    for b in title.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            path.push(b as char);
        } else {
            write!(path, "%{b:02X}").unwrap();
        }
    }
    path
}

fn discovery(worker: &Writer, data: &Value, query: &str) -> Result<HttpResponse> {
    if data["seerr_key"] != "fixture-private-key"
        || data["origin"] != "http://127.0.0.1:5055"
        || data["user_id"] != 7
    {
        return Ok(detail(503, "Seerr discovery is not configured"));
    }
    let q = param(query, "q").unwrap_or_default();
    let q = q.trim();
    if !(1..=200).contains(&q.chars().count()) {
        return Ok(detail(422, "q must contain 1 to 200 characters"));
    }
    let (title, year) = q
        .rsplit_once(' ')
        .and_then(|(name, y)| {
            let y = y
                .strip_prefix('(')
                .and_then(|s| s.strip_suffix(')'))
                .unwrap_or(y);
            (y.len() == 4 && matches!(y.parse::<u16>(), Ok(1900..=2099))).then_some((name, Some(y)))
        })
        .unwrap_or((q, None));
    // The fake accepts only the configured provider identity and a search GET.
    record(
        worker,
        json!(["seerr", "GET", search_path(title), data["user_id"]]),
    )?;
    let Some(results) = data["results"].as_array() else {
        return Ok(detail(503, "Seerr discovery is unavailable"));
    };
    let mut movies = Vec::new();
    for hit in results {
        let Some(id) = hit["id"].as_u64() else {
            continue;
        };
        let name = hit["title"].as_str().unwrap_or_default();
        let release = hit["releaseDate"]
            .as_str()
            .unwrap_or_default()
            .get(..4)
            .unwrap_or_default();
        if hit["mediaType"] != "movie"
            || normalized(name) != normalized(title)
            || year.is_some_and(|s| s != release)
        {
            continue;
        }
        let movie = (id, name, release.parse::<u32>().ok());
        if let Some(i) = movies.iter().position(|(key, _, _)| *key == id) {
            movies[i] = movie;
        } else {
            movies.push(movie);
        }
    }
    let items = worker
        .progress
        .get()
        .ok_or(InvalidQuery)?
        .read_progress(|tx| join(tx, movies))?;
    Ok(HttpResponse::json(
        200,
        &json!({"provider":"seerr","observed_at":"2026-01-01T12:00:00+00:00","catalog_projection":"joined","items":items}),
    ))
}

fn join(tx: &Transaction, movies: Vec<(u64, &str, Option<u32>)>) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    if movies.is_empty() {
        return Ok(items);
    }
    let viewer = ShadowViewerBinding {
        principal_scope: OWNER.into(),
        principal_user_id: USER.into(),
    };
    let mut live = authorization::load(tx, &viewer)?;
    // Pin authorization to the synthetic observation so a slow run cannot
    // consume the five-minute evidence window between worker generations.
    live.now_ms = live
        .delivery_offers
        .iter()
        .find(|o| o.offer_id == "offer:fixture:fx-a")
        .ok_or(InvalidQuery)?
        .observed_at_ms;
    let mut observations = tx.prepare(
        "SELECT provider_ids,observed_at FROM provider_media_items
        WHERE principal_scope=? AND provider=? AND provider_item_id=?",
    )?;
    let mut offers_for_work = tx.prepare(
        "SELECT offer_id,observed_at FROM media_delivery_offers
        WHERE principal_scope=? AND work_id=? ORDER BY observed_at DESC,offer_id LIMIT 100",
    )?;
    for (id, title, year) in movies {
        let work = format!("movie:tmdb:{id}");
        let mut records = live
            .catalog_items
            .iter()
            .filter(|c| c.work_id == work && c.freshness == "fresh")
            .collect::<Vec<_>>();
        records.sort_by_key(|c| (&c.provider, &c.provider_item_id));
        let mut catalog = Vec::new();
        for c in records.into_iter().take(100) {
            let (ids, observed) = observations
                .query_row(params![OWNER, c.provider, c.provider_item_id], |r| {
                    Ok((authorization::json(r, 0)?, r.get::<_, String>(1)?))
                })?;
            if ids != json!({"tmdb":id.to_string()}) {
                return Err(InvalidQuery);
            }
            let mut offers = Vec::new();
            let mut rows = offers_for_work.query(params![OWNER, work])?;
            while let Some(r) = rows.next()? {
                let key: String = r.get(0)?;
                let o = live
                    .delivery_offers
                    .iter()
                    .find(|o| o.offer_id == key)
                    .ok_or(InvalidQuery)?;
                if o.provider != c.provider
                    || o.provider_item_id != c.provider_item_id
                    || o.source_revision != c.source_revision
                {
                    continue;
                }
                let authorized =
                    authorize_delivery_offer(&live, OWNER, &key, live.now_ms).is_some();
                offers.push(json!({"offer_id":key,"edition_id":o.edition_id,"rendition_id":o.rendition_id,"readiness_observed":o.readiness,
                    "observed_at":r.get::<_,String>(1)?,"playback_authorized":authorized}));
            }
            catalog.push(json!({"provider":c.provider,"provider_item_id":c.provider_item_id,"provider_ids":ids,
                "media_identity":{"work_id":work,"edition_id":c.edition_id,"identity_namespace":"tmdb","identity_value":id.to_string()},
                "source_revision":c.source_revision,"observed_at":observed,"freshness":c.freshness,"offers":offers}));
        }
        items.push(json!({"work_id":work,"title":title,"release_year":year,"media_type":"movie","availability":"not_checked","catalog_items":catalog}));
    }
    Ok(items)
}
