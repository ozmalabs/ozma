// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Disposable provider reads only. No provider writeback endpoint exists.
#![cfg(unix)]

#[path = "provider_sync/peer.rs"]
mod peer;
#[path = "provider_sync/reader.rs"]
mod reader;
#[path = "provider_sync/store.rs"]
mod store;

use serde_json::{json, Value};
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

const NOW: &str = "2026-01-01T12:00:00+00:00";
const SAVED: &str = "2026-01-01T12:01:00+00:00";
const FIELDS: &str = concat!(
    "ProductionYear,DateCreated,DateLastSaved,Overview,Genres,Tags,Studios,People,ImageTags,",
    "BackdropImageTags,OriginalTitle,SortName,OfficialRating,CommunityRating,PremiereDate,",
    "RunTimeTicks,ProviderIds,UserData,IndexNumber,ParentIndexNumber,SeriesId,SeasonId,",
    "SeriesName,SeasonName,ParentId"
);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Viewer {
    Alice,
    Bob,
}

impl Viewer {
    fn name(self) -> &'static str {
        match self {
            Self::Alice => "alice",
            Self::Bob => "bob",
        }
    }

    fn token(self) -> &'static str {
        match self {
            Self::Alice => "synthetic-A.alpha_1~",
            Self::Bob => "synthetic-B.beta_2~",
        }
    }

    fn scope(self) -> String {
        format!("viewer:{}", self.name())
    }
}

fn contained(bytes: &[u8]) -> bool {
    [
        Viewer::Alice.token(),
        Viewer::Bob.token(),
        "private-sentinel",
        "MediaBrowser ",
    ]
    .iter()
    .all(|s| !bytes.windows(s.len()).any(|w| w == s.as_bytes()))
}

fn fixture() -> Command {
    let mut command = Command::new("python3");
    command
        .args([
            "-IB",
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/scripts/provider_sync_fixture.py"
            ),
        ])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

async fn python(port: u16) -> Vec<Value> {
    let spec = json!({"port":port, "alice":Viewer::Alice.token(), "bob":Viewer::Bob.token(),
        "steps":peer::STEPS.iter().map(|s|(s.viewer.name(),s.full)).collect::<Vec<_>>()});
    let mut child = fixture().spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(spec.to_string().as_bytes())
        .await
        .unwrap();
    let output = child.wait_with_output().await.unwrap();
    assert!(contained(&output.stdout) && contained(&output.stderr));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_progress_sync_matches_python_without_writeback() {
    timeout(Duration::from_secs(30), async {
        let reference = peer::Peer::start().await;
        let expected = python(reference.addr.port()).await;
        reference.finish().await;
        assert_eq!(expected.len(), peer::STEPS.len());
        // A UserData-only delta changes progress but not the fallback revision.
        let first = &expected[0]["alice"]["items"][0];
        let delta = &expected[2]["alice"]["items"][0];
        assert_eq!(first[2], delta[2]);
        assert_eq!(first[4]["position_ms"], 321);
        assert_eq!(delta[4]["position_ms"], 876);
        assert_eq!(expected[1]["bob"]["items"][0][4]["watched"], true);
        assert_eq!(expected[1]["alice"]["native"]["position_ms"], 899);
        let peer = peer::Peer::start().await;
        let mut sync = store::Store::new().await;
        for (i, step) in peer::STEPS.iter().enumerate() {
            let result = sync.run(peer.addr, step.viewer, step.full).await;
            let mut actual = sync.readback().await;
            actual["result"] = result;
            assert!(contained(actual.to_string().as_bytes()));
            assert_eq!(actual, expected[i], "sync step {i}");
        }
        peer.finish().await;
        sync.close().await;
    })
    .await
    .unwrap();
}
