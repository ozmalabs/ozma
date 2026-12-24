// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Compare signed catalog pages on both sides of a Unix worker handoff.
use super::*;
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
        for i in indices {
            let case = &reads[i];
            let reader = worker.auth.issue(&case.viewer, &[Scope::Read]);
            if i == change {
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
            assert!(!actual.to_string().contains("Private "));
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
