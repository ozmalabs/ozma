// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Compare signed catalog pages on both sides of a Unix worker handoff.
use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Deserialize;

#[derive(Deserialize)]
struct Read {
    viewer: String,
    query: String,
    status: u16,
    body: Value,
    page: bool,
}

#[derive(Deserialize)]
struct Corpus {
    #[serde(flatten)]
    fixture: Fixture,
    reads: Vec<Read>,
    restart: usize,
    change: usize,
    fresh: Value,
    stale: Value,
}

fn contained(body: &Value) {
    let public = |text: &str| {
        for private in [
            "Private ",
            "fixture-private-user-data",
            "87654321",
            "98765432",
            "viewer:fixture-user-2",
        ] {
            assert!(!text.contains(private), "foreign catalog data exposed");
        }
    };
    public(&body.to_string());
    if let Some(cursor) = body["next_cursor"].as_str() {
        let (payload, _) = cursor.split_once('.').unwrap();
        let text = String::from_utf8(URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap();
        public(&text);
        for field in [
            "UserData",
            "RunTimeTicks",
            "PlaybackPositionTicks",
            "3219999",
        ] {
            assert!(!text.contains(field), "progress in catalog cursor");
        }
    }
}

async fn progress(worker: &Generation, expected: &Value) {
    let token = worker.auth.issue("fixture-user-1", &[Scope::Read]);
    let path = format!("{A}&provider_item_id=fx-a&principal_scope=viewer%3Afixture-user-2");
    let body = get(worker, &path, Some(&token), 200).await;
    contained(&body);
    assert_eq!(&body, expected);
}

fn capture() -> Corpus {
    let output = std::process::Command::new("python3")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["-B", "scripts/progress_write_fixture.py", "browse"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

// Reproduce the visible effects of Python's completed empty scan atomically.
fn stale(db: &mut rusqlite::Connection) {
    let tx = db.transaction().unwrap();
    assert_eq!(tx.execute("UPDATE provider_media_items SET freshness='stale'
        WHERE principal_scope='viewer:fixture-user-1' AND provider='jellyfin' AND freshness='fresh'",[]).unwrap(),9);
    assert_eq!(
        tx.execute(
            "UPDATE media_scope_revisions SET revision=revision+1
        WHERE principal_scope='viewer:fixture-user-1'",
            []
        )
        .unwrap(),
        1
    );
    tx.commit().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_browse_matches_python_across_handoff() {
    let Corpus {
        fixture,
        reads,
        restart,
        change,
        fresh,
        stale: stale_progress,
    } = capture();
    let (scratch, _trace) = workspace(&fixture);
    let root = scratch.0.canonicalize().unwrap();
    let mut db = ManuallyDrop::new(Scratch(root.join("index"))).open();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    let before = progress_rows(&db);
    let initial: i64 = db
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap();
    let mut cursor = String::new();
    let mut collected = Vec::new();
    for (generation, indices) in [(1, 0..restart), (2, restart..reads.len())] {
        let mut worker = Generation::start(&root, generation).await;
        progress(&worker, &fresh).await;
        for i in indices {
            let case = &reads[i];
            let reader = worker.auth.issue(&case.viewer, &[Scope::Read]);
            if i == change {
                progress(&worker, &fresh).await;
                stale(&mut db);
            }
            let path = if case.page && !collected.is_empty() {
                // Use the TCP response's cursor verbatim, including after restart.
                assert!(!cursor.is_empty());
                let (filters, _) = case.query.rsplit_once("&cursor=").unwrap();
                format!("{BROWSE}?{filters}&cursor={cursor}")
            } else {
                format!("{BROWSE}?{}", case.query)
            };
            let actual = get(&worker, &path, Some(&reader), case.status).await;
            contained(&actual);
            assert_eq!(actual, case.body, "browse case {i}");
            if case.page {
                collected.extend_from_slice(actual["items"].as_array().unwrap());
                cursor = actual["next_cursor"].as_str().unwrap_or_default().into();
            }
            if i + 1 == change {
                assert!(cursor.is_empty());
                assert_eq!(json!(collected), actual["items"]);
            }
        }
        progress(
            &worker,
            if generation == 1 {
                &fresh
            } else {
                &stale_progress
            },
        )
        .await;
        worker.retire(false).await;
        let reader = worker.auth.issue("fixture-user-1", &[Scope::Read]);
        get(&worker, BROWSE, Some(&reader), 503).await;
        assert_eq!(
            db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            initial
        );
        assert_eq!(progress_rows(&db), before);
        assert!(!root.join("dispatches").exists());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_browse_rejects_unsupported_references() {
    let corpus = capture();
    let (scratch, _trace) = workspace(&corpus.fixture);
    let root = scratch.0.canonicalize().unwrap();
    let db = ManuallyDrop::new(Scratch(root.join("index"))).open();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    let original:String=db.query_row("SELECT raw_reference FROM provider_media_items
        WHERE provider='jellyfin' AND principal_scope='viewer:fixture-user-1' AND provider_item_id='fx-a'",[],|r|r.get(0)).unwrap();
    let replace = |raw: &str| {
        assert_eq!(db.execute("UPDATE provider_media_items SET raw_reference=?
            WHERE provider='jellyfin' AND principal_scope='viewer:fixture-user-1' AND provider_item_id='fx-a'",[raw]).unwrap(),1);
    };
    let mut worker = Generation::start(&root, 1).await;
    let reader = worker.auth.issue("fixture-user-1", &[Scope::Read]);
    let before = progress_rows(&db);
    for raw in [
        "{",
        "[]",
        "{}",
        r#"{"Id":"other"}"#,
        r#"{"Id":"fx-a","Id":"fx-a"}"#,
        r#"{"Id":"fx-a","Path":"fixture-private-user-data"}"#,
        r#"{"Id":"fx-a","UserData":{"Played":true,"Private":"fixture-private-user-data"}}"#,
        r#"{"Id":"fx-a","UserData":null}"#,
        r#"{"Id":"fx-a","UserData":{}}"#,
        r#"{"Id":"fx-a","UserData":{"Played":1}}"#,
        r#"{"Id":"fx-a","UserData":{"Played":true,"PlaybackPositionTicks":false}}"#,
        r#"{"Id":"fx-a","UserData":{"Played":false,"PlaybackPositionTicks":-1}}"#,
        r#"{"Id":"fx-a","RunTimeTicks":0}"#,
        r#"{"Id":"fx-a","RunTimeTicks":1.5}"#,
        r#"{"Id":"fx-a","RunTimeTicks":"fixture-private-user-data"}"#,
        r#"{"Id":"fx-a","RunTimeTicks":9223372036854775808}"#,
    ] {
        replace(raw);
        let denial = get(&worker, BROWSE, Some(&reader), 503).await;
        contained(&denial);
        assert_eq!(denial, json!({"detail":"Media catalog is unavailable"}));
    }
    replace(&original);
    progress(&worker, &corpus.fresh).await;
    let page = get(&worker, &format!("{BROWSE}?limit=3"), Some(&reader), 200).await;
    assert_eq!(page, corpus.reads[0].body);
    worker.retire(false).await;
    assert_eq!(progress_rows(&db), before);
    assert!(!root.join("dispatches").exists());
}
