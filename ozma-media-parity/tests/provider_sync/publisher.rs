// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use sha2::{Digest, Sha256};
use std::{io::Read, os::unix::fs::OpenOptionsExt, path::Path};
struct Publisher<'a> {
    root: &'a Path,
    check: &'a (dyn Fn(&Connection) -> Result<()> + Sync),
    before_commit: &'a (dyn Fn() -> Result<()> + Sync),
}

const MIB: usize = 1024 * 1024;

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn local(root: &Path, item: &str, hint: &Value) -> Option<PathBuf> {
    let base = root.symlink_metadata().ok()?;
    if !base.is_dir() || base.mode() & 0o777 != 0o700 {
        return None;
    }
    let media = root.join("media");
    let dir = media.symlink_metadata().ok()?;
    let key = item.chars().next()?;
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

const BLOCK: usize = 64 * 1024;

struct VerifiedFile {
    file: fs::File,
    path: PathBuf,
    stamp: fs::Metadata,
    hash: String,
    first: u8,
}

impl VerifiedFile {
    fn unchanged(&self) -> bool {
        let matches = |m: fs::Metadata| {
            let identity = |v: &fs::Metadata| {
                (
                    v.dev(),
                    v.ino(),
                    v.len(),
                    v.mtime(),
                    v.mtime_nsec(),
                    v.ctime(),
                    v.ctime_nsec(),
                )
            };
            m.is_file()
                && m.nlink() == 1
                && m.mode() & 0o077 == 0
                && identity(&m) == identity(&self.stamp)
        };
        self.file.metadata().is_ok_and(matches)
            && self.path.symlink_metadata().is_ok_and(matches)
            && self.path.canonicalize().is_ok_and(|path| path == self.path)
    }

    fn open(path: &Path, limit: usize) -> Option<Self> {
        let mut file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .ok()?;
        let stamp = file.metadata().ok()?;
        if !stamp.is_file() || stamp.nlink() != 1 || stamp.len() == 0 || stamp.len() > limit as u64
        {
            return None;
        }
        let mut hash = Sha256::new();
        let mut block = vec![0; BLOCK];
        let mut first = None;
        let mut remaining = stamp.len() as usize;
        while remaining > 0 {
            let n = remaining.min(BLOCK);
            file.read_exact(&mut block[..n]).ok()?;
            first.get_or_insert(block[0]);
            hash.update(&block[..n]);
            remaining -= n;
        }
        let source = Self {
            file,
            path: path.into(),
            stamp,
            hash: format!("{:x}", hash.finalize()),
            first: first?,
        };
        source.unchanged().then_some(source)
    }
}

fn stable(path: &Path) -> Option<(String, u8)> {
    let source = VerifiedFile::open(path, 10 * MIB)?;
    Some((source.hash, source.first))
}

struct Movie {
    year: i64,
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
        let path = local(self.root, key_id, &first["Path"])?;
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
                || metadata["ProductionYear"] != self.movie.year
                || local(self.root, key_id, &metadata["Path"])? != path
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
                || local(self.root, key_id, &source["Path"])? != path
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
    publisher: &Publisher<'_>,
    db: &mut Connection,
    addr: SocketAddr,
    viewer: Viewer,
    now: DateTime<chrono::FixedOffset>,
    movie: &Movie,
) -> Result<usize> {
    let scope = viewer.scope();
    let at = now.to_rfc3339();
    {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        (publisher.check)(&tx)?;
        tx.execute("UPDATE media_offer_grants SET revoked_at=?1 WHERE principal_scope=?2 AND revoked_at IS NULL AND offer_id IN
        (SELECT offer_id FROM media_delivery_offers WHERE principal_scope=?2 AND json_extract(payload,'$.provider_item_id')=?3)",params![at,scope,movie.id])?;
        (publisher.check)(&tx)?;
        tx.commit()?;
    }
    let probe = Probe {
        addr,
        viewer,
        root: publisher.root,
        movie,
        now: at.clone(),
    };
    let offer = probe.verify().await;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    (publisher.check)(&tx)?;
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
    if published == 1 {
        (publisher.before_commit)()?;
    }
    (publisher.check)(&tx)?;
    tx.commit()?;
    Ok(published)
}

async fn discover_page(
    db: &mut Connection,
    publisher: &Publisher<'_>,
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
    (publisher.check)(db)?;
    let (generation, mut movies) = {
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
        let movies = tx
        .prepare(
            "SELECT provider_item_id,title,json_extract(provider_ids,'$.Tmdb'),source_revision,release_year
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
                year:r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>>>()?;
        tx.commit()?;
        (generation, movies)
    };
    let next = (movies.len() > limit).then(|| movies[limit - 1].id.clone());
    movies.truncate(limit);
    let mut published = 0;
    for movie in &movies {
        if movie.id.len() != 32 || !movie.id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(InvalidQuery);
        }
        published += refresh(publisher, db, addr, viewer, now, movie).await?;
    }
    // Python publishes per item; a stale cursor cannot roll back earlier grants.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    (publisher.check)(&tx)?;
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
    (publisher.check)(&tx)?;
    tx.commit()?;
    Ok(json!(published))
}
