// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! One movie, one local rendition, one item per viewer's complete generation.
use super::*;
use sha2::{Digest, Sha256};
use std::{io::Read, os::unix::fs::OpenOptionsExt, path::Path};
#[path = "source_peer.rs"]
mod source_peer;
const ITEM: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MIB: usize = 1024 * 1024;

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn local(root: &Path, hint: &Value) -> Option<PathBuf> {
    let media = root.join("media");
    let dir = media.symlink_metadata().ok()?;
    let path = media.join("movie.mp4");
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

struct Probe<'a> {
    addr: SocketAddr,
    viewer: Viewer,
    root: &'a Path,
    revision: String,
    now: String,
}
impl Probe<'_> {
    async fn verify(&self) -> Option<Value> {
        let viewer = self.viewer;
        let name = viewer.name();
        let item = format!("/Items/{ITEM}?UserId={name}");
        reader::verify_viewer(self.addr, viewer).await.ok()?;
        let first = reader::get(self.addr, viewer, &format!("{item}&Fields=Path"), MIB)
            .await
            .ok()?;
        if first["Id"] != ITEM {
            return None;
        }
        let path = local(self.root, &first["Path"])?;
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
            if metadata["Id"] != ITEM
                || metadata["Type"] != "Movie"
                || metadata["Name"] != "Synthetic"
                || metadata["ProductionYear"] != 2026
                || local(self.root, &metadata["Path"])? != path
                || metadata["ProviderIds"]["Tmdb"] != "101"
            {
                return None;
            }
            let playback = reader::get(
                self.addr,
                viewer,
                &format!("/Items/{ITEM}/PlaybackInfo?UserId={name}"),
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
                || local(self.root, &source["Path"])? != path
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
        let target = format!("/Videos/{ITEM}/stream?UserId={name}&Static=true&MediaSourceId={id}");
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
            &digest(format!("{scope}\0{ITEM}\0{id}").as_bytes())[..32]
        );
        let evidence = json!({"kind":"destination_readback","reference":format!("jellyfin:{ITEM}:{id}"),"provider_item_id":ITEM,
            "location_id":format!("http://{}",self.addr),"source_revision":self.revision,"observed_at":self.now,"estimate_ms":null,
            "content_sha256":hash,"destination_path_sha256":digest(path.as_os_str().as_encoded_bytes()),"video_codec":codec,"width":width,"height":height});
        Some(
            json!({"offer_id":key,"work_id":"movie:tmdb:101","edition_id":format!("jellyfin:{ITEM}"),"rendition_id":format!("jellyfin-source:{id}"),
            "provider":"jellyfin","provider_item_id":ITEM,"principal_scope":scope,"source_revision":self.revision,"readiness":"ready",
            "observed_at":self.now,"video_codec":codec,"width":width,"height":height,"audio_track_ids":audio,"subtitle_track_ids":subs,
            "verified_readiness_evidence":evidence,"activation_time_ms":null,"activation_estimate_evidence":null}),
        )
    }
}

async fn discover(
    store: &Store,
    addr: SocketAddr,
    viewer: Viewer,
    now: DateTime<chrono::FixedOffset>,
) -> Result<usize> {
    reader::verify_viewer(addr, viewer)
        .await
        .map_err(|_| InvalidQuery)?;
    let mut db = store.open()?;
    let scope = viewer.scope();
    let (revision,generation):(String,i64)=db.query_row("SELECT source_revision,snapshot_revision FROM provider_media_items
        JOIN media_sync_state USING(provider,principal_scope) WHERE provider='jellyfin' AND principal_scope=? AND state='complete'
        AND freshness='fresh' AND media_type='movie' AND provider_item_id=? AND title='Synthetic' AND release_year=2026
        AND json_extract(provider_ids,'$.Tmdb')='101' AND snapshot_revision>0",[&scope,ITEM],|r|Ok((r.get(0)?,r.get(1)?)))?;
    let at = now.to_rfc3339();
    db.execute("UPDATE media_offer_grants SET revoked_at=?1 WHERE principal_scope=?2 AND revoked_at IS NULL AND offer_id IN
        (SELECT offer_id FROM media_delivery_offers WHERE principal_scope=?2 AND json_extract(payload,'$.provider_item_id')=?3)",params![at,scope,ITEM])?;
    let probe = Probe {
        addr,
        viewer,
        root: &store.root.0,
        revision,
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
            WHERE excluded.observed_at>media_delivery_offers.observed_at",params![key,payload["work_id"].as_str(),at,payload.to_string(),scope,ITEM,probe.revision])?;
        if published == 1 {
            tx.execute("INSERT INTO media_offer_grants(principal_scope,grant_id,offer_id,permissions,valid_from,valid_until)
                VALUES(?,?,?,'[\"playback.read\"]',?,?)",params![scope,grant,key,at,(now+TimeDelta::minutes(5)).to_rfc3339()])?;
        }
    }
    if tx.execute("INSERT INTO media_offer_discovery_state(principal_scope,catalog_revision,after_provider_item_id,updated_at)
        SELECT principal_scope,snapshot_revision,NULL,? FROM media_sync_state WHERE provider='jellyfin' AND principal_scope=? AND state='complete' AND snapshot_revision=?
        ON CONFLICT(principal_scope) DO UPDATE SET catalog_revision=excluded.catalog_revision,after_provider_item_id=NULL,updated_at=excluded.updated_at",params![at,scope,generation])?!=1 {return Err(InvalidQuery);}
    tx.commit()?;
    Ok(published)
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
            let count = discover(&store, peer.addr, viewer, now).await.unwrap();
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
