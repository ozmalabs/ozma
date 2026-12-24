// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Replay Python's synthetic provider observations against the leased index.
use super::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct Read {
    viewer: String,
    query: String,
    status: u16,
    body: Value,
    change: Option<[String; 4]>,
}

#[derive(Deserialize)]
struct Corpus {
    #[serde(flatten)]
    fixture: Fixture,
    reads: Vec<Read>,
    restart: usize,
}

fn capture() -> Corpus {
    let output = std::process::Command::new("python3")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["-B", "scripts/progress_write_fixture.py", "provider"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jellyfin_provider_progress_matches_python_across_handoff() {
    let Corpus {
        fixture,
        reads,
        restart,
    } = capture();
    let [post] = fixture.cases.as_slice() else {
        panic!("expected one native write")
    };
    let (scratch, _trace) = workspace(&fixture);
    let root = scratch.0.canonicalize().unwrap();
    let db = ManuallyDrop::new(Scratch(root.join("index"))).open();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    db.execute_batch(
        "CREATE TABLE changes_seen(kind TEXT);
        CREATE TRIGGER provider_changed AFTER UPDATE ON provider_media_items
          BEGIN INSERT INTO changes_seen VALUES('provider'); END;
        CREATE TRIGGER native_inserted AFTER INSERT ON media_playback_progress
          BEGIN INSERT INTO changes_seen VALUES('native'); END;
        CREATE TRIGGER native_updated AFTER UPDATE ON media_playback_progress
          BEGIN INSERT INTO changes_seen VALUES('native'); END;",
    )
    .unwrap();
    let log = root.join("dispatches");
    fs::write(&log, []).unwrap();
    fs::write(root.join("clock"), &post.now).unwrap();
    let before = progress_rows(&db);
    let mut changes = 0;
    assert_eq!(reads[restart - 1].body, reads[restart].body);
    for (generation, batch) in [(1, &reads[..restart]), (2, &reads[restart..])] {
        let mut worker = Generation::start(&root, generation).await;
        // This corpus contains private nested keys outside the browse allowlist.
        let reader = worker.auth.issue("fixture-user-1", &[Scope::Read]);
        assert_eq!(
            get(&worker, BROWSE, Some(&reader), 503).await,
            json!({"detail":"Media catalog is unavailable"})
        );
        for (i, case) in batch.iter().enumerate() {
            if generation == 1 && i == 1 {
                let writer = worker.auth.issue("fixture-user-1", &[Scope::Write]);
                assert_eq!(
                    send(&worker.router, Some(&writer), &post.raw).await,
                    (200, post.body.clone())
                );
            }
            if let Some(change) = &case.change {
                assert_eq!(db.execute(
                    "UPDATE provider_media_items SET freshness=?,raw_reference=?,source_revision=?,observed_at=?
                     WHERE provider='jellyfin' AND principal_scope='viewer:fixture-user-1' AND provider_item_id='fx-a'",
                    rusqlite::params_from_iter(change)).unwrap(),1);
                changes += 1;
            }
            let reader = worker.auth.issue(&case.viewer, &[Scope::Read]);
            let path = format!("{PATH}?{}", case.query);
            let actual = get(&worker, &path, Some(&reader), case.status).await;
            assert!(!actual.to_string().contains("fixture-private-user-data"));
            assert_eq!(actual, case.body, "generation {generation}, case {i}");
            let written = generation == 2 || i > 0;
            assert_eq!(
                &progress_rows(&db),
                if written { &post.rows } else { &before }
            );
            assert_eq!(
                fs::read(&log).unwrap(),
                b"post\n".repeat(usize::from(written))
            );
            let counts:(i64,i64) = db.query_row("SELECT coalesce(sum(kind='native'),0), coalesce(sum(kind='provider'),0) FROM changes_seen",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
            assert_eq!(counts, (i64::from(written), changes));
        }
        worker.retire(false).await;
    }
    assert_eq!(progress_rows(&db), post.rows);
    assert_eq!(fs::read(log).unwrap(), b"post\n");
}
