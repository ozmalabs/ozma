// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Revision-bound movie pages, one local rendition per item.
use super::*;
include!("publisher.rs");
#[path = "source_peer.rs"]
mod source_peer;

impl source_peer::Peer {
    pub async fn new(root: PathBuf, viewer: Viewer, case: source_peer::Case) -> Self {
        Self::page(root, viewer, &[('a', case)]).await
    }
    pub async fn page(root: PathBuf, viewer: Viewer, items: &[(char, source_peer::Case)]) -> Self {
        use source_peer::Case::*;
        let mut requests = Vec::new();
        if !items.is_empty() {
            requests.push((0, 'a', Ready));
        }
        for &(key, case) in items {
            let last = match case {
                Outside | Link => 2,
                WrongViewer => 3,
                SwappedItem | SwappedFile => 7,
                SwappedSource => 8,
                _ => 9,
            };
            requests.extend((1..=last).map(|n| (n, key, case)));
        }
        Self::launch(root, viewer, requests, false).await
    }
}

async fn discover(
    store: &Store,
    addr: SocketAddr,
    viewer: Viewer,
    now: DateTime<chrono::FixedOffset>,
    limit: usize,
) -> Result<Value> {
    let mut db = store.open()?;
    let publisher = Publisher {
        root: &store.root.0,
        check: &|db| store.check(db),
        before_commit: &|| Ok(()),
    };
    discover_page(&mut db, &publisher, addr, viewer, now, limit).await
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
