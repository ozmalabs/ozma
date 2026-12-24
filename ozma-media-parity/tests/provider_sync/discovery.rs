// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Revision-bound movie pages, one local rendition per item.
use super::*;
use sha2::{Digest, Sha256};
use std::{io::Read, os::unix::fs::OpenOptionsExt, path::Path};
#[path = "source_peer.rs"]
mod source_peer;

const MIB: usize = 1024 * 1024;

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn local(root: &Path, movie: &Movie, hint: &Value) -> Option<PathBuf> {
    let media = root.join("media");
    let dir = media.symlink_metadata().ok()?;
    let key = movie.id.chars().next()?;
    let path = media.join(match key {
        'a' => "movie.mp4".into(),
        'b'..='e' => format!("{key}.mp4"),
        _ => return None,
    });
    if !dir.is_dir() || dir.mode() & 0o777 != 0o700 || hint.as_str()? != path.to_str()? {
        return None;
    }
    let info = path.symlink_metadata().ok()?;
    (info.is_file()
        && info.nlink() == 1
        && info.mode() & 0o077 == 0
        && path.canonicalize().ok()? == path)
        .then_some(path)
}

fn stable(path: &Path) -> Option<(String, u8)> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let identity = |m: fs::Metadata| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec());
    let before = file.metadata().ok()?;
    if !before.is_file() || before.len() > MIB as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MIB as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 != before.len() || identity(before) != identity(file.metadata().ok()?) {
        return None;
    }
    Some((digest(&bytes), *bytes.first()?))
}

struct Movie {
    id: String,
    title: String,
    tmdb: String,
    revision: String,
}
struct Probe<'a> {
    movie: &'a Movie,
    addr: SocketAddr,
    viewer: Viewer,
    root: &'a Path,
    now: String,
}
impl Probe<'_> {
    async fn verify(&self) -> Option<Value> {
        let viewer = self.viewer;
        let name = viewer.name();
        let key_id = self.movie.id.as_str();
        let item = format!("/Items/{key_id}?UserId={name}");
        reader::verify_viewer(self.addr, viewer).await.ok()?;
        let first = reader::get(self.addr, viewer, &format!("{item}&Fields=Path"), MIB)
            .await
            .ok()?;
        if first["Id"] != key_id {
            return None;
        }
        let path = local(self.root, self.movie, &first["Path"])?;
        let mut inspected = None;
        let mut fingerprint = None;
        for pass in 0..2 {
            if pass == 1 {
                let expected = stable(&path)?;
                let current = stable(&path)?;
                if expected != current {
                    return None;
                }
                fingerprint = Some(current);
            }
            reader::verify_viewer(self.addr, viewer).await.ok()?;
            let metadata = reader::get(
                self.addr,
                viewer,
                &format!("{item}&Fields=Path%2CProviderIds%2CProductionYear%2CType"),
                MIB,
            )
            .await
            .ok()?;
            if metadata["Id"] != key_id
                || metadata["Type"] != "Movie"
                || metadata["Name"] != self.movie.title
                || metadata["ProductionYear"] != 2026
                || local(self.root, self.movie, &metadata["Path"])? != path
                || metadata["ProviderIds"]["Tmdb"] != self.movie.tmdb
            {
                return None;
            }
            let playback = reader::get(
                self.addr,
                viewer,
                &format!("/Items/{key_id}/PlaybackInfo?UserId={name}"),
                MIB * (2 - pass),
            )
            .await
            .ok()?;
            let [source] = playback["MediaSources"].as_array()?.as_slice() else {
                return None;
            };
            let id = source["Id"].as_str()?;
            if id.is_empty()
                || !id.bytes().all(|b| b.is_ascii_alphanumeric())
                || local(self.root, self.movie, &source["Path"])? != path
            {
                return None;
            }
            let streams = source["MediaStreams"].as_array()?;
            if streams.len() > 256 {
                return None;
            }
            let mut videos = streams.iter().filter(|s| s["Type"] == "Video");
            let video = videos.next()?;
            if videos.next().is_some() {
                return None;
            }
            let tracks = |kind: &str| {
                streams
                    .iter()
                    .filter(|s| s["Type"] == kind)
                    .filter_map(|s| s["Index"].as_i64().map(|n| n.to_string()))
                    .collect::<std::collections::BTreeSet<_>>()
            };
            let rendition = (
                id.to_owned(),
                video["Codec"].as_str()?.to_ascii_lowercase(),
                video["Width"].as_u64()?,
                video["Height"].as_u64()?,
                tracks("Audio"),
                tracks("Subtitle"),
            );
            if rendition.1.is_empty()
                || rendition.2 == 0
                || rendition.3 == 0
                || inspected.as_ref().is_some_and(|prior| prior != &rendition)
            {
                return None;
            }
            inspected = Some(rendition);
        }
        let (id, codec, width, height, audio, subs) = inspected?;
        let (hash, byte) = fingerprint?;
        let target =
            format!("/Videos/{key_id}/stream?UserId={name}&Static=true&MediaSourceId={id}");
        let (head, body) = reader::request(self.addr, viewer, &target, 1, true)
            .await
            .ok()?;
        let total = head
            .lines()
            .find_map(|l| l.strip_prefix("content-range: bytes 0-0/"))?;
        if body != [byte]
            || total.is_empty()
            || total.starts_with('0')
            || !total.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let scope = viewer.scope();
        let key = format!(
            "jellyfin:{}",
            &digest(format!("{scope}\0{key_id}\0{id}").as_bytes())[..32]
        );
        let evidence = json!({"kind":"destination_readback","reference":format!("jellyfin:{key_id}:{id}"),"provider_item_id":key_id,
            "location_id":format!("http://{}",self.addr),"source_revision":self.movie.revision,"observed_at":self.now,"estimate_ms":null,
            "content_sha256":hash,"destination_path_sha256":digest(path.as_os_str().as_encoded_bytes()),"video_codec":codec,"width":width,"height":height});
        Some(
            json!({"offer_id":key,"work_id":format!("movie:tmdb:{}",self.movie.tmdb),"edition_id":format!("jellyfin:{key_id}"),"rendition_id":format!("jellyfin-source:{id}"),
            "provider":"jellyfin","provider_item_id":key_id,"principal_scope":scope,"source_revision":self.movie.revision,"readiness":"ready",
            "observed_at":self.now,"video_codec":codec,"width":width,"height":height,"audio_track_ids":audio,"subtitle_track_ids":subs,
            "verified_readiness_evidence":evidence,"activation_time_ms":null,"activation_estimate_evidence":null}),
        )
    }
}

async fn refresh(
    store: &Store,
    db: &mut Connection,
    addr: SocketAddr,
    viewer: Viewer,
    now: DateTime<chrono::FixedOffset>,
    movie: &Movie,
) -> Result<usize> {
    let scope = viewer.scope();
    let at = now.to_rfc3339();
    db.execute("UPDATE media_offer_grants SET revoked_at=?1 WHERE principal_scope=?2 AND revoked_at IS NULL AND offer_id IN
        (SELECT offer_id FROM media_delivery_offers WHERE principal_scope=?2 AND json_extract(payload,'$.provider_item_id')=?3)",params![at,scope,movie.id])?;
    let probe = Probe {
        addr,
        viewer,
        root: &store.root.0,
        movie,
        now: at.clone(),
    };
    let offer = probe.verify().await;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    store.check(&tx)?;
    let mut published = 0;
    if let Some(payload) = offer {
        let key = payload["offer_id"].as_str().ok_or(InvalidQuery)?;
        let grant = format!(
            "jellyfin-viewer:{}",
            &digest(format!("{scope}\0{key}\0{at}").as_bytes())[..32]
        );
        published=tx.execute("INSERT INTO media_delivery_offers(principal_scope,offer_id,work_id,observed_at,payload)
            SELECT principal_scope,?1,?2,?3,?4 FROM provider_media_items WHERE provider='jellyfin' AND principal_scope=?5
            AND provider_item_id=?6 AND freshness='fresh' AND source_revision=?7
            ON CONFLICT(principal_scope,offer_id) DO UPDATE SET observed_at=excluded.observed_at,payload=excluded.payload
            WHERE excluded.observed_at>media_delivery_offers.observed_at",params![key,payload["work_id"].as_str(),at,payload.to_string(),scope,movie.id,movie.revision])?;
        if published == 1 {
            tx.execute("INSERT INTO media_offer_grants(principal_scope,grant_id,offer_id,permissions,valid_from,valid_until)
                VALUES(?,?,?,'[\"playback.read\"]',?,?)",params![scope,grant,key,at,(now+TimeDelta::minutes(5)).to_rfc3339()])?;
        }
    }
    tx.commit()?;
    Ok(published)
}

async fn discover(
    store: &Store,
    addr: SocketAddr,
    viewer: Viewer,
    now: DateTime<chrono::FixedOffset>,
    limit: usize,
) -> Result<Value> {
    if !(1..=20).contains(&limit) {
        return Ok(json!("limit"));
    }
    reader::verify_viewer(addr, viewer)
        .await
        .map_err(|_| InvalidQuery)?;
    let scope = viewer.scope();
    let mut db = store.open()?;
    let tx = db.transaction()?;
    let Some((generation, after)) = tx
        .query_row(
            "SELECT snapshot_revision,after_provider_item_id FROM media_sync_state s
         LEFT JOIN media_offer_discovery_state d ON s.principal_scope=d.principal_scope
         AND d.catalog_revision=s.snapshot_revision WHERE s.provider='jellyfin'
         AND s.principal_scope=? AND state='complete' AND snapshot_revision>0",
            [&scope],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
    else {
        return Ok(json!(0));
    };
    let mut movies = tx
        .prepare(
            "SELECT provider_item_id,title,json_extract(provider_ids,'$.Tmdb'),source_revision
             FROM provider_media_items WHERE principal_scope=?1 AND provider='jellyfin'
             AND freshness='fresh' AND media_type='movie' AND (?2 IS NULL OR provider_item_id>?2)
             ORDER BY provider_item_id LIMIT ?3",
        )?
        .query_map(params![scope, after, limit + 1], |r| {
            Ok(Movie {
                id: r.get(0)?,
                title: r.get(1)?,
                tmdb: r.get(2)?,
                revision: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>>>()?;
    tx.commit()?;
    let next = (movies.len() > limit).then(|| movies[limit - 1].id.clone());
    movies.truncate(limit);
    let mut published = 0;
    for movie in &movies {
        if movie.id.len() != 32 || !movie.id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(InvalidQuery);
        }
        published += refresh(store, &mut db, addr, viewer, now, movie).await?;
    }
    // Python publishes per item; a stale cursor cannot roll back earlier grants.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    store.check(&tx)?;
    let updated = tx.execute(
        "INSERT INTO media_offer_discovery_state(principal_scope,catalog_revision,after_provider_item_id,updated_at)
        SELECT principal_scope,snapshot_revision,?,? FROM media_sync_state WHERE provider='jellyfin'
        AND principal_scope=? AND state='complete' AND snapshot_revision=?
        ON CONFLICT(principal_scope) DO UPDATE SET catalog_revision=excluded.catalog_revision,
        after_provider_item_id=excluded.after_provider_item_id,updated_at=excluded.updated_at",
        params![next, now.to_rfc3339(), scope, generation],
    )?;
    if updated != 1 {
        return Ok(json!("stale"));
    }
    tx.commit()?;
    Ok(json!(published))
}

async fn command(store: &mut Store, line: &str) -> Value {
    store
        .child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{line}\n").as_bytes())
        .await
        .unwrap();
    let Some(response) = store.lines.next_line().await.unwrap() else {
        use tokio::io::AsyncReadExt;
        let mut err = Vec::new();
        store
            .child
            .stderr
            .take()
            .unwrap()
            .read_to_end(&mut err)
            .await
            .unwrap();
        assert!(contained(&err));
        panic!("{}", String::from_utf8_lossy(&err));
    };
    assert!(contained(response.as_bytes()) && !response.contains(store.root.0.to_str().unwrap()));
    serde_json::from_str(&response).unwrap()
}

// Compare every offer and grant outside the exact page, including the other
// viewer's copies of the same provider IDs and all historic grant timestamps.
fn siblings(state: &Value, viewer: Viewer, keys: &str) -> Value {
    let scope = viewer.scope();
    let untouched: Vec<_> = state["offers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| {
            o["principal_scope"] != scope
                || !keys.contains(
                    o["provider_item_id"]
                        .as_str()
                        .unwrap()
                        .chars()
                        .next()
                        .unwrap(),
                )
        })
        .collect();
    let grants: Vec<_> = state["grants"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|g| untouched.iter().any(|o| o["offer_id"] == g[0]["offer_id"]))
        .collect();
    json!([
        untouched,
        grants,
        state["cursors"][usize::from(viewer == Viewer::Alice)]
    ])
}

#[tokio::test]
async fn discovery_pages_resume_after_restart_and_reject_stale_cursor() {
    timeout(Duration::from_secs(60), exercise_pages())
        .await
        .unwrap();
}

async fn exercise_pages() {
    use source_peer::Case::*;
    use Viewer::*;

    let mut store = Store::new().await;
    assert_eq!(command(&mut store, "pages").await, true);
    let mut prior = command(&mut store, "offers").await;
    // Expected item order is independent of either client's cursor logic.
    let cursor = |generation, key: &str| {
        json!([
            generation,
            key.chars().next().map(|c| c.to_string().repeat(32))
        ])
    };
    let plan = [
        (Alice, 0, "", Ready, json!("limit"), Value::Null),
        (Alice, 21, "", Ready, json!("limit"), Value::Null),
        (Alice, 2, "ab", Ready, json!(2), cursor(1, "b")),
        (Bob, 1, "a", Ready, json!(1), cursor(1, "a")),
        (Alice, 2, "cd", Ready, json!(2), cursor(1, "d")),
        (Bob, 20, "bcde", Ready, json!(4), cursor(1, "")),
        (Alice, 2, "e", Ready, json!(1), cursor(1, "")),
        // Wrap. A rejected final item still occupies its slot.
        (Alice, 2, "ab", BadByte, json!(1), cursor(1, "b")),
        (Alice, 1, "c", Revision, json!(0), cursor(1, "c")),
        // Both offers commit; the final generation check rejects advancement.
        (Alice, 2, "de", Generation, json!("stale"), cursor(1, "c")),
        (Alice, 3, "abc", Ready, json!(3), cursor(2, "c")),
        (Alice, 2, "de", Ready, json!(2), cursor(2, "")),
        (Bob, 2, "ab", Ready, json!(2), cursor(1, "b")),
    ];
    for (i, (viewer, limit, keys, last, result, position)) in plan.into_iter().enumerate() {
        if i == 4 || last == Generation || i == 10 {
            assert_eq!(command(&mut store, "restart").await, prior);
            assert_eq!(command(&mut store, "offers").await, prior);
        }
        let mut items: Vec<_> = keys.chars().map(|c| (c, Ready)).collect();
        if let Some(item) = items.last_mut() {
            item.1 = last;
        }
        let peer = source_peer::Peer::page(store.root.0.clone(), viewer, &items).await;
        let spec = json!({"viewer":viewer.name(),"token":viewer.token(),"port":peer.addr.port(),"limit":limit});
        let expected = command(&mut store, &spec.to_string()).await;
        peer.check(1);
        assert_eq!(expected[0], result, "Python page {i}");
        let now = DateTime::parse_from_rfc3339(NOW).unwrap() + TimeDelta::seconds(i as i64 + 1);
        assert_eq!(
            discover(&store, peer.addr, viewer, now, limit)
                .await
                .unwrap(),
            result,
            "Rust page {i}"
        );
        peer.check(2);
        let actual = command(&mut store, "offers").await;
        assert_eq!(actual, expected[1], "page {i}");
        assert_eq!(actual["cursors"][usize::from(viewer == Bob)], position);
        assert_eq!(
            siblings(&actual, viewer, keys),
            siblings(&prior, viewer, keys)
        );
        if last == Generation {
            assert_eq!(
                actual["grants"].as_array().unwrap().len(),
                prior["grants"].as_array().unwrap().len() + 2
            );
        }
        prior = actual;
    }
    assert_eq!(prior["offers"].as_array().unwrap().len(), 10);
    assert_eq!(
        prior["grants"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|g| g[1] == true)
            .count(),
        10
    );
    store.close().await;
}

#[tokio::test]
async fn source_discovery_matches_python() {
    use source_peer::Case::*;
    timeout(Duration::from_secs(40), async {
        let mut store = Store::new().await;
        assert_eq!(command(&mut store, "sources").await, true);
        let mut bob = None;
        for (i, case) in [
            Ready,
            Ready,
            BadByte,
            Ready,
            SwappedSource,
            Ready,
            SwappedItem,
            Ready,
            Outside,
            Link,
            Ready,
            SwappedFile,
            BadRange,
            WrongViewer,
            Ready,
            Revision,
            Ready,
        ]
        .into_iter()
        .enumerate()
        {
            let viewer = if i == 0 { Viewer::Bob } else { Viewer::Alice };
            let peer = source_peer::Peer::new(store.root.0.clone(), viewer, case).await;
            let root = store.root.0.clone();
            let restore = || {
                if case == SwappedFile {
                    fs::rename(root.join("original.mp4"), root.join("media/movie.mp4")).unwrap();
                }
            };
            let spec =
                json!({"viewer":viewer.name(),"token":viewer.token(),"port":peer.addr.port()});
            let expected = command(&mut store, &spec.to_string()).await;
            peer.check(1);
            restore();
            let now = DateTime::parse_from_rfc3339(NOW).unwrap() + TimeDelta::seconds(i as i64 + 1);
            let count = discover(&store, peer.addr, viewer, now, 1).await.unwrap();
            peer.check(2);
            restore();
            let observed = command(&mut store, "offers").await;
            assert_eq!(count, usize::from(case == Ready), "{case:?}");
            assert_eq!(expected[0], count);
            assert_eq!(observed, expected[1], "{case:?}");
            let grants = observed["grants"].as_array().unwrap();
            assert_eq!(
                grants.iter().filter(|g| g[1] == true).count(),
                1 + usize::from(i > 0 && case == Ready)
            );
            assert_eq!(
                grants.last().unwrap(),
                bob.get_or_insert_with(|| grants.last().unwrap().clone())
            );
            if i == 16 {
                assert_eq!(observed["offers"][0]["source_revision"], "revision-2");
            }
        }
        store.close().await;
    })
    .await
    .unwrap();
}
