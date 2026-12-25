// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded Jellyfin library fixture. Only mapping rows are writable.
use super::*;
use crate::shadow::{
    authorize_delivery_offer, percent_decode_query_component as decode, sqlite::authorization,
    ShadowSnapshot, ShadowViewerBinding,
};
use rusqlite::{
    Connection, Error::InvalidQuery, OpenFlags, OptionalExtension, Result, Transaction,
};
pub(super) mod extras;
mod tests;

const OWNER: &str = "11111111-1111-4111-8111-111111111111";
const MOVIES: &str = "viewer:fixture-user-1";
const SHOWS: &str = "viewer:shows";
const CONFIG: &str = "private/connection/library-scope";
const TYPES: [&str; 3] = ["movie", "series", "episode"];

fn detail(code: u16, msg: &str) -> HttpResponse {
    response(code, json!({"detail":msg}))
}
fn wrong_user() -> HttpResponse {
    detail(404, "User not found")
}
fn no_view() -> HttpResponse {
    detail(404, "Library view not found")
}

struct Query(Vec<(String, String)>);
impl Query {
    fn new(s: &str) -> Self {
        Self(
            s.split('&')
                .map(|part| {
                    let (k, v) = part.split_once('=').unwrap_or((part, ""));
                    (decode(k), decode(v))
                })
                .collect(),
        )
    }
    fn first(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }
    fn last(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

pub(super) fn serve(
    worker: &Writer,
    cx: &Cx,
    request: &HttpRequest,
    user: &str,
    server: &str,
) -> HttpResponse {
    let path = request.path.strip_prefix("/emby").unwrap_or(&request.path);
    let parts = path.trim_start_matches('/').split('/').collect::<Vec<_>>();
    let query = Query::new(&request.query);
    if let Some(reply) = extras::standalone(worker, cx, request, user, &parts, &query) {
        return reply;
    }
    let route = match parts.as_slice() {
        ["Users", id, rest @ ..] => {
            if *id != user {
                return wrong_user();
            }
            rest
        }
        rest => rest,
    };
    // A literal such as Latest is an item_id under /Users/{id}/Items/.
    let scoped = parts.first() == Some(&"Users");
    let filters = !scoped && matches!(route, ["Items", "Filters" | "Filters2"] | ["Studios"]);
    if !scoped
        && matches!(route, ["Items", _, _])
        && query
            .first("UserId")
            .is_some_and(|s| !s.is_empty() && s != user)
    {
        return wrong_user();
    }
    let resume = route == ["UserItems", "Resume"];
    if (filters && query.first("userId") != Some(user))
        || (!scoped
            && (resume || matches!(route, ["UserViews"] | ["Items", "Latest"]))
            && query.last("userId") != Some(user))
    {
        return wrong_user();
    }
    let mut max = None;
    if resume {
        let kinds = query
            .0
            .iter()
            .filter(|(k, _)| k == "mediaTypes")
            .map(|(_, v)| v.to_ascii_lowercase())
            .collect::<Vec<_>>();
        if !kinds.is_empty()
            && !kinds
                .iter()
                .any(|s| matches!(s.as_str(), "video" | "movie" | "episode"))
        {
            return response(200, json!([]));
        }
        let Ok(n) = query.last("limit").unwrap_or("12").trim().parse::<i64>() else {
            return detail(422, "Resume page size must be an integer");
        };
        if !(1..=100).contains(&n) {
            return detail(422, "Resume page size is outside its supported bound");
        }
        max = Some(n as usize);
    }
    let Ok(scope) = fs::read_to_string(worker.root.join(CONFIG)) else {
        return unavailable();
    };
    if scope.is_empty() {
        return detail(503, "Media catalog is not configured");
    }
    if user != OWNER || !matches!(scope.as_str(), MOVIES | SHOWS) {
        return detail(403, "Media catalog is not bound to this user");
    }
    let run = || {
        watches::fence(worker, cx)?;
        let raw = fs::read_to_string(worker.root.join("private/connection/library-ids.json"))
            .map_err(|_| InvalidQuery)?;
        let ids = crate::wire::strict_parse(&raw).map_err(|_| InvalidQuery)?;
        let mut db = Connection::open_with_flags(
            worker.root.join("compat/compat.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        let mapping = db.transaction()?;
        let index = worker.progress.get().ok_or(InvalidQuery)?;
        let result = index.read_progress(|tx| {
            let library = Library {
                tx,
                mapping: &mapping,
                scope: &scope,
                server,
                ids: &ids[&scope],
            };
            if let ["Items", id, "Images", kind, tail @ ..] = route {
                let missing = || detail(404, "Artwork is unavailable");
                if scope != MOVIES {
                    return Ok(missing());
                }
                let Some(key) = library.resolve(id)? else {
                    return Ok(missing());
                };
                let raw = tail
                    .first()
                    .copied()
                    .or_else(|| query.last("image_index"))
                    .unwrap_or("0");
                let Ok(n) = raw.parse::<i64>() else {
                    return Ok(detail(422, "Artwork identity is invalid"));
                };
                if !(0..=3).contains(&n)
                    || !matches!(
                        *kind,
                        "Primary"
                            | "Thumb"
                            | "Logo"
                            | "Art"
                            | "Banner"
                            | "Disc"
                            | "Box"
                            | "Backdrop"
                    )
                {
                    return Ok(detail(422, "Artwork identity is invalid"));
                }
                let access = native_reads::artwork::Access::Jellyfin {
                    viewer: user.into(),
                    item: (*id).into(),
                    login: format!("{:x}", Sha256::digest(token(request).ok_or(InvalidQuery)?)),
                };
                let reply =
                    native_reads::artwork::read(tx, worker, cx, ("item", &key, kind, n), access)
                        .unwrap_or_else(|_| detail(503, "Media artwork is unavailable"));
                return Ok(if reply.status == 200 {
                    reply.header("x-content-type-options", "nosniff")
                } else {
                    reply
                });
            }
            if route == ["Sessions"] {
                library.sessions(
                    token(request).ok_or(InvalidQuery)?,
                    hls::prepare::transcode::clock(&worker.root)?.map(|t| t.timestamp()),
                )
            } else {
                library.read(route, &query, scoped, max)
            }
        })?;
        watches::fence(worker, cx)?;
        let credential = token(request).ok_or(InvalidQuery)?;
        if mutations::user(&worker.root, credential)?.as_deref() != Some(user)
            || viewer(worker, user).is_none()
        {
            return Ok(unauthorized());
        }
        mapping.commit()?;
        Ok::<_, rusqlite::Error>(result)
    };
    run().unwrap_or_else(|_| unavailable())
}

struct Library<'a> {
    tx: &'a Transaction<'a>,
    mapping: &'a Connection,
    scope: &'a str,
    server: &'a str,
    ids: &'a Value,
}
impl Library<'_> {
    fn read(
        &self,
        route: &[&str],
        query: &Query,
        scoped: bool,
        max: Option<usize>,
    ) -> Result<HttpResponse> {
        match route {
            ["Views" | "UserViews"] => {
                let views = [self.view("movie")?, self.view("series")?];
                Ok(response(200, json!({"Items":views,"TotalRecordCount":2})))
            }
            ["Items", "Filters" | "Filters2"] | ["Studios"] if !scoped => {
                if let Some(parent) = query.first("ParentId").filter(|s| !s.is_empty()) {
                    if self.folder(parent).is_none() {
                        return Ok(no_view());
                    }
                }
                if route == ["Studios"] {
                    return Ok(response(200, json!([])));
                }
                Ok(response(
                    200,
                    json!({"Genres":[],"Studios":[],"Tags":[],"OfficialRatings":[],
                    "Years":[],"PersonTypes":[],"Persons":[],"PersonIds":[]}),
                ))
            }
            ["Items"] => self.list(query, false, None),
            ["Items", "Latest"] | ["UserItems", "Resume"] if !scoped => self.list(query, true, max),
            ["Items", id] => {
                if query
                    .first("UserId")
                    .is_some_and(|u| !u.is_empty() && u != OWNER)
                {
                    return Ok(wrong_user());
                }
                if let Some(kind) = self.folder(id) {
                    return Ok(response(200, self.view(kind)?));
                }
                self.detail(id, false)
            }
            ["Items" | "UserItems", id, "UserData"] => self.detail(id, true),
            ["Items", id, kind] => self.related(id, kind),
            _ => Err(InvalidQuery),
        }
    }
    fn folder(&self, id: &str) -> Option<&'static str> {
        TYPES
            .into_iter()
            .find(|kind| self.ids["views"][*kind] == id)
    }
    fn view(&self, kind: &str) -> Result<Value> {
        let count: i64 = self.tx.query_row(
            "SELECT count(*) FROM provider_media_items
            WHERE principal_scope=? AND media_type=? AND freshness='fresh'",
            [self.scope, kind],
            |r| r.get(0),
        )?;
        let name = match kind {
            "movie" => "Movies",
            "series" => "Series",
            _ => "Episodes",
        };
        Ok(
            json!({"Name":name,"Id":self.ids["views"][kind],"ServerId":self.server,"Type":"CollectionFolder",
            "CollectionType":if kind=="movie"{"movies"}else{"tvshows"},"IsFolder":true,"ChildCount":count}),
        )
    }
    fn resolve(&self, id: &str) -> Result<Option<String>> {
        self.mapping
            .query_row(
                "SELECT provider_item_id FROM compat_item_ids
            WHERE compat_id=? AND user_id=? AND principal_scope=? AND provider='jellyfin'",
                [id, OWNER, self.scope],
                |r| r.get(0),
            )
            .optional()
    }
    fn detail(&self, id: &str, data: bool) -> Result<HttpResponse> {
        let missing = || detail(404, "Item not found");
        let Some(key) = self.resolve(id)? else {
            return Ok(missing());
        };
        let mut live = self.live()?;
        let Some(doc) = self.item(&key, live.as_mut())? else {
            return Ok(missing());
        };
        if doc["Id"] != id {
            return Err(InvalidQuery);
        }
        if data {
            return Ok(HttpResponse::json(200, &doc["UserData"])
                .header("cache-control", "private, no-store")
                .header("x-ozma-progress-mode", "provider-read-only"));
        }
        Ok(response(200, doc))
    }
    fn live(&self) -> Result<Option<ShadowSnapshot>> {
        if self.scope == SHOWS {
            return Ok(None);
        }
        let mut snapshot = authorization::load(
            self.tx,
            &ShadowViewerBinding {
                principal_user_id: OWNER.into(),
                principal_scope: self.scope.into(),
            },
        )?;
        snapshot.now_ms = snapshot
            .delivery_offers
            .iter()
            .find(|o| o.offer_id == "offer:fixture:fx-a")
            .ok_or(InvalidQuery)?
            .observed_at_ms;
        Ok(Some(snapshot))
    }
    fn list(&self, q: &Query, array: bool, resume: Option<usize>) -> Result<HttpResponse> {
        let mut kinds = Vec::new();
        for s in q
            .first("IncludeItemTypes")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let k = s.to_ascii_lowercase();
            if !TYPES.contains(&k.as_str()) || kinds.contains(&k) {
                return Ok(detail(
                    422,
                    "IncludeItemTypes contains an unsupported media type",
                ));
            }
            kinds.push(k);
        }
        if let Some(id) = q.first("ParentId").filter(|s| !s.is_empty()) {
            let Some(k) = self.folder(id) else {
                return Ok(no_view());
            };
            kinds = vec![k.into()];
        }
        let (Ok(start), Ok(limit)) = (
            q.first("StartIndex").unwrap_or("0").trim().parse::<i64>(),
            q.first("Limit").unwrap_or("100").trim().parse::<i64>(),
        ) else {
            return Ok(detail(422, "StartIndex and Limit must be integers"));
        };
        if !(0..=10000).contains(&start) || !(1..=100).contains(&limit) {
            return Ok(detail(422, "Catalog page is outside its supported bounds"));
        }
        let prefix = q
            .first("SearchTerm")
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        if prefix.chars().count() > 200 {
            return Ok(detail(422, "SearchTerm is too long"));
        }
        let mut stmt = self.tx.prepare(
            "SELECT provider_item_id,media_type,title_key FROM provider_media_items
            WHERE principal_scope=? AND provider='jellyfin' AND freshness='fresh'
            ORDER BY title_key COLLATE NOCASE,provider,provider_item_id LIMIT 1001",
        )?;
        let mut rows = stmt.query([self.scope])?;
        let mut selected = Vec::new();
        let mut scanned = 0;
        while let Some(row) = rows.next()? {
            scanned += 1;
            if scanned > 1000 {
                return Err(InvalidQuery);
            }
            if (kinds.is_empty() || kinds.contains(&row.get::<_, String>(1)?))
                && row.get::<_, String>(2)?.starts_with(&prefix)
            {
                selected.push(row.get::<_, String>(0)?);
            }
        }
        let total = selected.len();
        let mut items = Vec::new();
        let mut live = self.live()?;
        for key in selected.iter().skip(start as usize).take(limit as usize) {
            let item = self.item(key, live.as_mut())?.ok_or(InvalidQuery)?;
            let data = &item["UserData"];
            if resume.is_none()
                || (data["Played"] != true
                    && data["PlaybackPositionTicks"].as_i64().unwrap_or_default() > 0)
            {
                items.push(item);
            }
        }
        if let Some(n) = resume {
            items.truncate(n);
        }
        Ok(response(
            200,
            if array {
                json!(items)
            } else {
                json!({"Items":items,"TotalRecordCount":total,"StartIndex":start,"ServerId":self.server})
            },
        ))
    }
    fn item(&self, key: &str, live: Option<&mut ShadowSnapshot>) -> Result<Option<Value>> {
        let sql="SELECT title,media_type,release_year,provider_ids,raw_reference,observed_at FROM provider_media_items
            WHERE principal_scope=? AND provider='jellyfin' AND provider_item_id=? AND freshness='fresh'";
        let row = self
            .tx
            .query_row(sql, [self.scope, key], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    authorization::json(r, 3)?,
                    authorization::json(r, 4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .optional()?;
        let Some((title, kind, year, ids, raw, observed)) = row else {
            return Ok(None);
        };
        let ty = match kind.as_str() {
            "movie" => "Movie",
            "series" => "Series",
            "episode" => "Episode",
            _ => return Err(InvalidQuery),
        };
        let id = self.ids["items"][key].as_str().ok_or(InvalidQuery)?;
        self.mapping.execute("INSERT OR IGNORE INTO compat_item_ids
            (compat_id,user_id,principal_scope,provider,provider_item_id) VALUES(?,?,?,'jellyfin',?)",
            [id,OWNER,self.scope,key])?;
        if self.resolve(id)?.as_deref() != Some(key) {
            return Err(InvalidQuery);
        }
        let mut playable = false;
        let mut data = json!({});
        let source = &raw["UserData"];
        if let Some(snapshot) = live {
            let item = snapshot
                .catalog_items
                .iter_mut()
                .find(|c| c.provider == "jellyfin" && c.provider_item_id == key)
                .ok_or(InvalidQuery)?;
            item.observed_at = Some(observed);
            item.provider_runtime_ticks = raw["RunTimeTicks"].as_i64();
            item.provider_user_data =
                source["Played"]
                    .as_bool()
                    .map(|played| crate::shadow::ShadowProviderUserData {
                        played,
                        position_ticks: source["PlaybackPositionTicks"].as_i64(),
                    });
            let work = item.work_id.clone();
            playable = snapshot.delivery_offers.iter().any(|o| {
                o.provider == "jellyfin"
                    && o.provider_item_id == key
                    && o.work_id == work
                    && o.edition_id == format!("jellyfin:{key}")
                    && authorize_delivery_offer(snapshot, self.scope, &o.offer_id, snapshot.now_ms)
                        .is_some()
            });
            let p = crate::shadow::provider_playback_progress(snapshot, self.scope, &work, key);
            if let Some(ms) = p["position_ms"].as_i64() {
                data = json!({"Played":p["watched"],"PlaybackPositionTicks":ms*10000});
                if let Some(duration) = p["duration_ms"].as_i64() {
                    data["RunTimeTicks"] = json!(duration * 10000);
                }
            }
        }
        let projected = data.get("Played").is_some();
        for k in [
            "Played",
            "PlaybackPositionTicks",
            "PlayCount",
            "LastPlayedDate",
            "IsFavorite",
            "PlayedPercentage",
        ] {
            if (projected && matches!(k, "Played" | "PlaybackPositionTicks"))
                || (!projected && k == "PlayedPercentage")
            {
                continue;
            }
            if let Some(v) = source.get(k) {
                data[k] = v.clone();
            }
        }
        let mut doc = json!({"Id":id,"Name":title,"Type":ty,"MediaType":"Video","IsFolder":false,"CanPlay":playable,
            "MediaSourceCount":u8::from(playable),"ServerId":self.server,"ProviderIds":ids,"UserData":data});
        if let Some(year) = year {
            doc["ProductionYear"] = json!(year);
        }
        for k in [
            "Overview",
            "Genres",
            "Tags",
            "OriginalTitle",
            "SortName",
            "OfficialRating",
            "CommunityRating",
            "PremiereDate",
            "RunTimeTicks",
            "IndexNumber",
            "ParentIndexNumber",
            "SeriesName",
            "SeasonName",
        ] {
            if let Some(v) = raw.get(k) {
                doc[k] = v.clone();
            }
        }
        let mut art=self.tx.prepare("SELECT image_type,sha256 FROM media_migration_artwork WHERE principal_scope=? AND provider='jellyfin' AND entity_type='item' AND entity_id=? AND image_type IN ('Primary','Backdrop') AND image_index=0 AND state='current'")?;
        let mut rows = art.query([self.scope, key])?;
        while let Some(row) = rows.next()? {
            doc["ImageTags"][row.get::<_, String>(0)?] = json!(row.get::<_, String>(1)?);
        }
        Ok(Some(doc))
    }
}
