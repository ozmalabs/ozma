// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
mod crash;
mod expiry;
mod switching;
use direct::connection::tests::{exchange, oracle};
use tokio::io::{AsyncBufReadExt, BufReader};

#[test]
fn cpu_master_rejects_mismatched_streams() {
    let reference = json!({"streams":[{"codec_type":"video","codec_name":"h264","width":320,"height":240,"pix_fmt":"yuv420p","profile":"High","level":13,"extradata":"\n00000000: 0000 0167 6400 0dac  ..."},
        {"codec_type":"audio","codec_name":"aac","profile":"LC","channels":2,"sample_rate":"48000"}]});
    assert!(validate_profile(&reference, false, false).is_some());
    for (stream, field, value) in [
        (0, "extradata", json!("00000000: 0000 0167 6401 0dac  ...")),
        (0, "width", json!(426)),
        (0, "height", json!(360)),
        (0, "level", json!(21)),
        (1, "profile", json!("HE-AAC")),
        (1, "channels", json!(1)),
        (1, "sample_rate", json!("44100")),
    ] {
        let mut bad = reference.clone();
        bad["streams"][stream][field] = value;
        assert!(validate_profile(&bad, false, false).is_none());
    }
}

async fn start(root: &Path, generation: u64) -> Generation {
    let w = Generation::with_profile(root, generation, ErrorProfile::A4)
        .await
        .unwrap();
    fs::write(root.join(ORIGIN), format!("http://{}", w.router.addr)).unwrap();
    w
}

pub(in super::super::super::super) async fn get(
    w: &Generation,
    path: &str,
    expected: u16,
) -> Vec<u8> {
    let addr = w.router.addr;
    let mut input = BufReader::new(tokio::net::TcpStream::connect(addr).await.unwrap());
    input
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await
        .unwrap();
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert!(input.read_line(&mut head).await.unwrap() > 0 && head.len() < 8192);
    }
    let code = head
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u16>()
        .unwrap();
    assert_eq!(code, expected);
    assert!(!head.contains("api_key") && !head.contains("set-cookie"));
    let mut bytes = Vec::new();
    input
        .take(MAX as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .unwrap();
    assert!(bytes.len() <= MAX);
    if code == 200 {
        assert!(head.contains("cache-control: private, no-store"));
        let mime = if path.contains(".ts?") {
            "video/mp2t"
        } else {
            "application/vnd.apple.mpegurl"
        };
        assert!(head.contains(&format!("content-type: {mime}")));
        assert!(head
            .lines()
            .any(|s| s == format!("content-length: {}", bytes.len())));
    }
    bytes
}

struct Package {
    item: String,
    play: String,
    id: String,
    master: String,
}
impl Package {
    fn persisted(root: &Path, login: &str) -> Self {
        Self::with_duration(root, login, 20000000)
    }
    fn with_duration(root: &Path, login: &str, duration: i64) -> Self {
        let db = compat(root).unwrap();
        let (item,play,id,ttl):(String,String,String,i64)=db.query_row("SELECT s.item_id,s.session_id,h.hls_session_id,t.expires_at-unixepoch()
            FROM compat_sessions s JOIN compat_session_hls h ON h.play_session_id=s.session_id
            JOIN compat_stream_tickets t ON t.token_hash=s.token_hash AND t.item_id=s.item_id AND t.user_id=s.user_id AND t.grant_id=s.grant_id AND t.offer_id=s.offer_id
            WHERE s.token_hash=? AND s.user_id=? AND s.offer_id=? AND s.grant_id='grant:fixture:fx-zero' AND s.state='created' AND s.duration_ticks=?
            AND t.revoked_at IS NULL ORDER BY t.expires_at DESC LIMIT 1",params![format!("{:x}",Sha256::digest(login)),USER,OFFER,duration],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
        assert!((14000..=14400).contains(&ttl));
        assert!(valid_id(&id));
        assert_eq!(play.len(), 36);
        let (size, p) = inspect(&root.join("hls").join(&id)).unwrap();
        assert_eq!(Some(p), pins(root, &id));
        let index = database(root).unwrap();
        let total:u64=index.query_row("SELECT total_bytes FROM media_hls_sessions WHERE session_id=? AND principal_scope=? AND state='ready' AND audio_stream_index=1 AND audio_language='eng'",[&id,SCOPE],|r|r.get(0)).unwrap();
        assert_eq!(size, total);
        Self {
            item,
            play,
            id,
            master: String::new(),
        }
    }
    fn event(&self) -> String {
        json!({"ItemId":self.item,"PlaySessionId":self.play}).to_string()
    }
    fn accept(&mut self, w: &Generation, doc: &mut Value) {
        let src = doc["MediaSources"][0].as_object_mut().unwrap();
        self.master = src
            .remove("DirectStreamUrl")
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned();
        let expected = format!(
            "/Videos/{}/hls/{}/{}/master.m3u8?PlaySessionId={}&api_key=",
            self.item, self.play, self.id, self.play
        );
        let ticket = self.master.strip_prefix(&expected).unwrap();
        assert_eq!(ticket.len(), 43);
        for k in ["Path", "StreamUrl"] {
            assert!(src.remove(k).unwrap() == format!("http://{}{}", w.router.addr, self.master));
        }
        let hash = format!("{:x}", Sha256::digest(ticket));
        assert_eq!(
            compat(&w.root)
                .unwrap()
                .query_row(
                    "SELECT count(*) FROM compat_stream_tickets WHERE ticket_hash=?",
                    [hash],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
    }
    async fn follow(&self, w: &Generation, prefix: &str, case: &Value) -> String {
        let mut target = self.master.clone();
        let ticket = self.master.split_once("api_key=").unwrap().1;
        for (i, asset) in ASSETS[1..].iter().enumerate() {
            let bytes = get(w, &format!("{prefix}{target}"), 200).await;
            let text = std::str::from_utf8(&bytes).unwrap();
            let links = text
                .lines()
                .filter(|s| !s.is_empty() && !s.starts_with('#'))
                .collect::<Vec<_>>();
            assert_eq!(links.len(), 1);
            target = links[0].to_owned();
            assert!(
                target
                    == format!(
                        "/Videos/{}/hls/{}/{}/{asset}?api_key={ticket}&PlaySessionId={}",
                        self.item, self.play, self.id, self.play
                    )
            );
            let child = if i == 0 {
                *asset
            } else {
                asset.strip_prefix("240p/").unwrap()
            };
            let normalized = text.replace(&target, child);
            let stored = fs::read(w.root.join("hls").join(&self.id).join(ASSETS[i])).unwrap();
            assert!(stored == normalized.as_bytes());
            assert!(
                normalized == case["playlists"][i],
                "playlist {i} differs from the Python response"
            );
            if i == 0 {
                assert_eq!(normalized, MASTER);
            }
        }
        let segment = get(w, &format!("{prefix}{target}"), 200).await;
        validate_segment(&segment)
            .await
            .expect("delivered CPU profile");
        assert!(segment == fs::read(w.root.join("hls").join(&self.id).join(ASSETS[2])).unwrap());
        Self::decode(&segment).await;
        target
    }
    async fn decode(segment: &[u8]) {
        let mut decode = Command::new("/usr/bin/ffmpeg")
            .env_clear()
            .kill_on_drop(true)
            .args([
                "-nostdin",
                "-v",
                "error",
                "-xerror",
                "-protocol_whitelist",
                "pipe",
                "-f",
                "mpegts",
                "-i",
                "pipe:0",
                "-map",
                "0:v:0",
                "-map",
                "0:a:0",
                "-f",
                "null",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        decode
            .stdin
            .take()
            .unwrap()
            .write_all(segment)
            .await
            .unwrap();
        assert!(decode.wait().await.unwrap().success());
    }
    fn cleaned(&self, root: &Path) {
        let db = compat(root).unwrap();
        assert_eq!(
            db.query_row(
                "SELECT state FROM compat_sessions WHERE session_id=?",
                [&self.play],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "stopped"
        );
        for (db, table) in [
            (&db, "compat_session_hls"),
            (&db, "fixture_transcode_link"),
            (&database(root).unwrap(), "fixture_transcode_owner"),
            (&database(root).unwrap(), "fixture_hls_pins"),
            (&database(root).unwrap(), "fixture_hls_reservation"),
        ] {
            assert_eq!(
                db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, usize>(0))
                    .unwrap(),
                0
            );
        }
        assert_eq!(
            database(root)
                .unwrap()
                .query_row(
                    "SELECT count(*) FROM media_hls_sessions WHERE offer_id=?",
                    [OFFER],
                    |r| r.get::<_, usize>(0)
                )
                .unwrap(),
            0
        );
        assert!(!root.join("hls").join(&self.id).exists());
        let dirs = fs::read_dir(root.join("hls"))
            .unwrap()
            .map(|e| e.unwrap())
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name())
            .collect::<Vec<_>>();
        assert_eq!(dirs, [SESSION]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jellyfin_playback_info_transcodes_over_tcp() {
    for media in [false, true] {
        let (scratch, _trace) = workspace(&capture_fixture());
        let root = scratch.0.canonicalize().unwrap();
        super::super::tests::python(&root, None);
        let cases = oracle(&root, &["transcode"]);
        if media {
            tickets::provision(&root);
        }
        let mut generation = 1;
        let mut w = start(&root, generation).await;
        let mut tokens = Vec::new();
        for name in ["one", "two", "one"] {
            let (code, _, doc) = exchange(
                &w,
                "POST",
                "/Users/AuthenticateByName",
                "",
                &json!({"Username":name,"Pw":format!("synthetic-{name}")}).to_string(),
            )
            .await;
            assert_eq!(code, 200);
            tokens.push(doc["AccessToken"].as_str().unwrap().to_owned());
        }
        let auth = |i: usize| format!("X-Emby-Token: {}\r\n", tokens[i]);
        let mut attempts = 0;
        let mut issued = 0;
        let count = |table: &str| {
            compat(&root)
                .unwrap()
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
                    r.get::<_, usize>(0)
                })
                .unwrap()
        };
        assert_eq!(count("compat_session_hls"), 0);
        for c in &cases {
            let path = c["path"].as_str().unwrap();
            let body = c["data"].to_string();
            let prefix = if path.starts_with("/emby/") {
                "/emby"
            } else {
                ""
            };
            let headers = if prefix.is_empty() {
                auth(0)
            } else {
                format!("Authorization: MediaBrowser Token=\"{}\"\r\n", tokens[0])
            };
            if c.get("playlists").is_some() {
                assert_eq!(exchange(&w, "POST", path, "", &body).await.0, 401);
                assert_eq!(exchange(&w, "POST", path, &auth(1), &body).await.0, 404);
                attempts += 2;
            }
            let (code, head, mut doc) = exchange(&w, "POST", path, &headers, &body).await;
            attempts += 1;
            assert_eq!(json!(code), c["status"], "{path}");
            let play = doc.as_object_mut().unwrap().remove("PlaySessionId");
            if c.get("playlists").is_none() {
                assert_eq!(count("compat_sessions"), issued);
                assert_eq!(count("compat_stream_tickets"), issued);
                assert_eq!(doc, c["doc"]);
                continue;
            }
            assert!(head.contains("cache-control: private, no-store"));
            issued += 1;
            let mut pkg = Package::persisted(&root, &tokens[0]);
            assert_eq!(play.unwrap(), pkg.play);
            pkg.accept(&w, &mut doc);
            assert_eq!(doc, c["doc"]);
            let segment = timeout(LIMIT, pkg.follow(&w, prefix, c)).await.unwrap();
            assert_eq!(exchange(&w, "POST", path, &headers, &body).await.0, 503);
            attempts += 1;
            assert_eq!(count("compat_session_hls"), 1);
            assert_eq!(count("compat_stream_tickets"), issued);
            w.retire(false).await;
            generation += 1;
            let master = root.join("hls").join(&pkg.id).join(ASSETS[0]);
            for (old, new) in [
                ("510400", "464000"),
                ("64000d", "640015"),
                ("320x240", "426x240"),
                ("240p/", "360p/"),
            ] {
                fs::write(&master, MASTER.replace(old, new)).unwrap();
                assert!(
                    Generation::with_profile(&root, generation, ErrorProfile::A4)
                        .await
                        .is_none()
                );
                generation += 1;
            }
            fs::write(&master, MASTER).unwrap();
            w = start(&root, generation).await;
            timeout(
                LIMIT,
                pkg.follow(&w, if prefix.is_empty() { "/emby" } else { "" }, c),
            )
            .await
            .unwrap();
            let stop = format!("{prefix}/Sessions/Playing/Stopped");
            let login_db = compat(&root).unwrap();
            let hash = format!(
                "{:x}",
                Sha256::digest(pkg.master.split_once("api_key=").unwrap().1)
            );
            assert_eq!(login_db.execute("UPDATE compat_stream_tickets SET revoked_at=unixepoch() WHERE ticket_hash=?",[&hash]).unwrap(),1);
            get(&w, &segment, 401).await;
            login_db
                .execute(
                    "UPDATE compat_stream_tickets SET revoked_at=NULL WHERE ticket_hash=?",
                    [&hash],
                )
                .unwrap();
            assert_eq!(
                exchange(&w, "POST", &stop, &auth(2), &pkg.event()).await.0,
                404
            );
            attempts += 1;
            let db = database(&root).unwrap();
            let grant = |value: &str| {
                assert_eq!(db.execute(&format!("UPDATE media_offer_grants SET revoked_at={value} WHERE principal_scope=? AND offer_id=?"),[SCOPE,OFFER]).unwrap(),1)
            };
            grant("valid_from");
            get(&w, &pkg.master, 404).await;
            get(&w, &segment, 404).await;
            let (status, head, _) = exchange(&w, "POST", &stop, &headers, &pkg.event()).await;
            attempts += 1;
            assert_eq!(status, 204);
            assert!(head.contains("x-ozma-progress-mode: provider-read-only"));
            pkg.cleaned(&root);
            grant("NULL");
            get(&w, &pkg.master, 404).await;
            get(&w, &segment, 404).await;
            fs::write(root.join("lose-compat-response"), []).unwrap();
            assert_eq!(exchange(&w, "POST", path, &headers, &body).await.0, 504);
            attempts += 1;
            w.retire(true).await;
            let lost = Package::persisted(&root, &tokens[0]);
            issued += 1;
            assert_eq!(count("compat_sessions"), issued);
            assert_eq!(count("compat_stream_tickets"), issued);
            assert_eq!(count("compat_session_hls"), 1);
            generation += 1;
            w = start(&root, generation).await;
            assert_eq!(Package::persisted(&root, &tokens[0]).id, lost.id);
            assert_eq!(
                exchange(&w, "POST", &stop, &headers, &lost.event()).await.0,
                504
            );
            attempts += 1;
            w.retire(true).await;
            fs::remove_file(root.join("lose-compat-response")).unwrap();
            generation += 1;
            w = start(&root, generation).await;
            lost.cleaned(&root);
            assert_eq!(count("compat_sessions"), issued);
            assert_eq!(count("compat_stream_tickets"), issued);
            assert_eq!(
                fs::read(root.join("compat-posts")).unwrap().len(),
                attempts * 3
            );
        }
        w.retire(false).await;
    }
}
