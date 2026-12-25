// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use std::os::unix::process::ExitStatusExt;
use tokio::net::UnixListener;

pub(super) async fn interrupt(
    mut w: Generation,
    point: &str,
    path: &str,
    headers: &str,
    body: &str,
) -> String {
    let gate = w.root.join(point);
    let listener = UnixListener::bind(&gate).unwrap();
    let addr = w.router.addr;
    let kill = async {
        let (_socket, id, pid) = super::super::super::tests::paused(&listener).await;
        assert_eq!(w.child.id(), Some(pid));
        w.child.start_kill().unwrap();
        assert_eq!(w.child.wait().await.unwrap().signal(), Some(libc::SIGKILL));
        id
    };
    let request = async {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let wire=format!("POST {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\n\r\n{body}",body.len());
        stream.write_all(wire.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream
            .take(16385)
            .read_to_string(&mut response)
            .await
            .unwrap();
        assert!(
            response.starts_with("HTTP/1.1 504 ") && response.len() < 16385,
            "{point}: status {:?}",
            response
                .split_whitespace()
                .nth(1)
                .and_then(|n| n.parse::<u16>().ok())
        );
        let login = headers.trim().strip_prefix("X-Emby-Token: ").unwrap();
        assert!(!response.contains("api_key") && !response.contains(login));
    };
    let (id, ()) = tokio::join!(kill, request);
    w.host.fence_generation(&w.manifest.id, w.generation);
    for (_, name, _) in STORES {
        assert!(w
            .table
            .holders(&ResourceKey::new(LeaseKind::Storage, name))
            .is_empty());
    }
    w.listener.abort();
    fs::remove_file(gate).unwrap();
    id
}

fn count(db: &Connection, table: &str) -> usize {
    db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

// Exclude only the exact unpublished pair. Compare without printing identifiers.
fn retained(db: &Connection) -> Vec<String> {
    db.prepare(
        "SELECT session_id FROM compat_sessions WHERE session_id NOT IN
        (SELECT play FROM fixture_transcode_link WHERE phase='issued')
        UNION ALL SELECT ticket_hash FROM compat_stream_tickets WHERE ticket_hash NOT IN
        (SELECT ticket FROM fixture_transcode_link WHERE phase='issued') ORDER BY 1",
    )
    .unwrap()
    .query_map([], |r| r.get(0))
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn playback_info_sigkill_recovery() {
    for media in [false, true] {
        timeout(Duration::from_secs(150), exercise(media))
            .await
            .unwrap();
    }
}

async fn exercise(media: bool) {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    super::super::super::tests::python(&root, None);
    let cases = oracle(&root, &["transcode"]);
    let case = &cases[if media { 9 } else { 4 }];
    let path = case["path"].as_str().unwrap();
    let body = case["data"].to_string();
    let stop = if media {
        "/emby/Sessions/Playing/Stopped"
    } else {
        "/Sessions/Playing/Stopped"
    };
    if media {
        tickets::provision(&root);
    }
    let mut generation = 1;
    let mut w = start(&root, generation).await;
    let (code, _, doc) = exchange(
        &w,
        "POST",
        "/Users/AuthenticateByName",
        "",
        r#"{"Username":"one","Pw":"synthetic-one"}"#,
    )
    .await;
    assert_eq!(code, 200);
    let login = doc["AccessToken"].as_str().unwrap();
    let headers = format!("X-Emby-Token: {login}\r\n");
    let hls = root.join("hls");
    let sibling = || {
        ASSETS.map(|name| {
            let file = hls.join(SESSION).join(name);
            (
                fs::metadata(&file).unwrap().ino(),
                Sha256::digest(fs::read(file).unwrap()),
            )
        })
    };
    let original = sibling();
    let other = hls.join("dddddddddddddddddddddddddddddddd");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("keep"), b"unrelated").unwrap();
    let native = database(&root).unwrap();
    let db = compat(&root).unwrap();
    let mut attempts = 0;
    let mut issued = 0;
    let mut active: Option<Package> = None;
    for (point, phase) in [
        (publication::COMMITTED, ""),
        ("private/jf-pending.sock", "pending"),
        ("private/jf-issued.sock", "issued"),
        ("private/jf-binding.sock", "issued"),
        ("private/jf-bound.sock", "bound"),
        ("private/jf-stopping.sock", "bound"),
        ("private/jf-stopped.sock", "stopped"),
        // Previously stopped rows have the same login, item, offer and grant.
        ("private/jf-issued.sock", "issued"),
        ("private/jf-detached.sock", ""),
        ("private/jf-retired.sock", ""),
        ("private/jf-unlink.sock", ""),
    ] {
        let stopping = matches!(
            point,
            "private/jf-stopping.sock"
                | "private/jf-stopped.sock"
                | "private/jf-detached.sock"
                | "private/jf-retired.sock"
                | "private/jf-unlink.sock"
        );
        if stopping && active.is_none() {
            let (code, _, mut doc) = exchange(&w, "POST", path, &headers, &body).await;
            assert_eq!(code, 200);
            let mut pkg = Package::persisted(&root, login);
            pkg.accept(&w, &mut doc);
            active = Some(pkg);
            issued += 1;
            attempts += 1;
        }
        let id = if let Some(pkg) = &active {
            interrupt(w, point, stop, &headers, &pkg.event()).await
        } else {
            interrupt(w, point, path, &headers, &body).await
        };
        attempts += 1;
        generation += 1;
        let dir = hls.join(&id);
        let saved_phase = || {
            db.query_row(
                "SELECT phase FROM fixture_transcode_link WHERE hls=?",
                [&id],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .unwrap()
            .unwrap_or_default()
        };
        assert_eq!(saved_phase(), phase);
        let keep = retained(&db);
        if point == "private/jf-bound.sock" {
            issued += 1;
        }
        let expected = issued + usize::from(phase == "issued");
        for table in ["compat_sessions", "compat_stream_tickets"] {
            assert_eq!(count(&db, table), expected);
        }
        let retired = matches!(point, "private/jf-retired.sock" | "private/jf-unlink.sock");
        assert_eq!(
            count(&native, "fixture_hls_reservation"),
            usize::from(retired)
        );
        assert_eq!(
            count(&native, "fixture_transcode_owner"),
            usize::from(!retired)
        );
        if point == "private/jf-unlink.sock" {
            assert!(dir.exists() && inspect(&dir).is_none());
        } else {
            assert!(inspect(&dir).is_some());
        }
        if point == "private/jf-binding.sock" {
            db.execute("UPDATE fixture_transcode_link SET hls=?", [SESSION])
                .unwrap();
            assert!(
                Generation::with_profile(&root, generation, ErrorProfile::A4)
                    .await
                    .is_none()
            );
            generation += 1;
            assert_eq!(count(&db, "compat_sessions"), expected);
            assert_eq!(count(&db, "compat_stream_tickets"), expected);
            assert!(inspect(&dir).is_some());
            db.execute("UPDATE fixture_transcode_link SET hls=?", [&id])
                .unwrap();
        }
        if (point == "private/jf-issued.sock" && issued == 0) || phase == "stopped" {
            let before = inspect(&dir).unwrap();
            for (_, _, store) in STORES {
                let epoch = root.join(store).join(ozma_capability::leases::EPOCH_FILE);
                let saved = fs::read(&epoch).unwrap();
                fs::write(&epoch, "999").unwrap();
                assert!(
                    Generation::with_profile(&root, generation, ErrorProfile::A4)
                        .await
                        .is_none()
                );
                assert_eq!(saved_phase(), phase);
                assert_eq!(inspect(&dir).unwrap(), before);
                assert_eq!(count(&db, "compat_stream_tickets"), expected);
                fs::write(epoch, saved).unwrap();
            }
            let asset = dir.join(ASSETS[0]);
            let original = root.join("private/saved-master");
            fs::rename(&asset, &original).unwrap();
            fs::copy(&original, &asset).unwrap();
            assert!(
                Generation::with_profile(&root, generation, ErrorProfile::A4)
                    .await
                    .is_none()
            );
            generation += 1;
            assert_eq!(saved_phase(), phase);
            assert_eq!(inspect(&dir).unwrap(), before);
            fs::rename(original, asset).unwrap();
        }
        w = start(&root, generation).await;
        // Inspect before any request reaches the replacement.
        let bound = usize::from(phase == "bound");
        assert_eq!(count(&native, "fixture_hls_reservation"), 0);
        for table in ["fixture_transcode_owner", "fixture_hls_pins"] {
            assert_eq!(count(&native, table), bound);
        }
        for table in ["fixture_transcode_link", "compat_session_hls"] {
            assert_eq!(count(&db, table), bound);
        }
        for table in ["compat_sessions", "compat_stream_tickets"] {
            assert_eq!(count(&db, table), issued);
        }
        assert_eq!(count(&native, "media_hls_sessions"), 1 + bound);
        assert!(retained(&db) == keep);
        assert_eq!(
            fs::read(root.join("compat-posts")).unwrap().len(),
            attempts * 3
        );
        assert_eq!(sibling(), original);
        assert_eq!(fs::read(other.join("keep")).unwrap(), b"unrelated");
        if bound == 1 {
            let pkg = Package::persisted(&root, login);
            assert_eq!(pkg.id, id);
            for (i, name) in ASSETS[..2].iter().enumerate() {
                assert_eq!(
                    fs::read_to_string(dir.join(name)).unwrap(),
                    case["playlists"][i]
                );
            }
            validate_segment(&fs::read(dir.join(ASSETS[2])).unwrap())
                .await
                .expect("recovered CPU rendition");
            active = Some(pkg);
        } else {
            assert!(!dir.exists());
            if let Some(pkg) = active.take() {
                assert_eq!(pkg.id, id);
                assert_eq!(
                    db.query_row(
                        "SELECT state FROM compat_sessions WHERE session_id=?",
                        [pkg.play],
                        |r| r.get::<_, String>(0)
                    )
                    .unwrap(),
                    "stopped"
                );
                if !pkg.master.is_empty() {
                    get(&w, &pkg.master, 404).await;
                }
            }
        }
    }
    w.retire(false).await;
}
