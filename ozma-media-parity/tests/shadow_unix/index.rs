// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use ozma_media_parity::shadow::{ShadowObservation, ShadowScenario};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

async fn check(host: &Host, observation: &ShadowObservation) {
    let actual = outcome_to_projected(host.http(call_for(&observation.request, None)).await);
    assert_projected_matches_observed(&actual, &observation.response, &observation.id);
}

async fn unavailable(host: &Host, request: &ShadowRequest) {
    let actual = outcome_to_projected(host.http(call_for(request, None)).await);
    assert_eq!(actual.status, 503);
    assert_eq!(
        actual.body,
        json!({"detail":"Media progress is unavailable"})
    );
}

#[tokio::test]
async fn native_progress_index() {
    let mut python = Command::new(std::env::var("PYTHON").unwrap_or_else(|_| "python3".into()))
        .arg(harness_path("scripts/shadow_controller_capture.py"))
        .arg("--progress-index")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = python.stdin.take().unwrap();
    let mut lines = BufReader::new(python.stdout.take().unwrap()).lines();
    let (root, scenario): (PathBuf, ShadowScenario) =
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert!(scenario.snapshot.progress.is_empty());
    let db = root.join("progress.sqlite");
    let contents = || {
        [
            fs::read(&db).unwrap(),
            fs::read(root.join("progress.sqlite-wal")).unwrap(),
        ]
    };
    let before = contents();
    let process = UnixShadowProcess::spawn_with_index(
        &scenario.snapshot,
        signed_manifest_bytes(6).1,
        None,
        Some((&root, "progress.sqlite", "INDEX")),
    )
    .await;
    let host = process.host();
    let native = observation(&scenario, "progress-native-and-provider");
    assert_eq!(native.response.body["progress"]["position_ms"], 4200);
    for obs in &scenario.observations {
        check(host, obs).await;
    }
    let mut spoofed = native.clone();
    spoofed.request.query.push_str(
        "&principal_scope=viewer%3Afixture-user-2&db_path=missing.sqlite&path=file%3Aother.sqlite",
    );
    check(host, &spoofed).await;
    assert!(before == contents());
    for (action, position) in [("save", 6000), ("pending", 6000), ("commit", 12000)] {
        input
            .write_all(format!("{action}\n").as_bytes())
            .await
            .unwrap();
        let obs: ShadowObservation =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(obs.response.body["progress"]["position_ms"], position);
        assert_eq!(obs.response.body["progress"]["watched"], action == "commit");
        let before = contents();
        check(host, &obs).await;
        check(
            host,
            observation(&scenario, "progress-other-viewer-data-isolated"),
        )
        .await;
        check(
            host,
            observation(&scenario, "progress-provider-only-missing-native-edition"),
        )
        .await;
        assert!(before == contents());
    }
    let moved = root.join("offline");
    fs::rename(&db, &moved).unwrap();
    unavailable(host, &native.request).await;
    assert!(!db.exists());
    check(host, observation(&scenario, "progress-wrong-user")).await;
    std::os::unix::fs::symlink(&moved, &db).unwrap();
    unavailable(host, &native.request).await;
    fs::remove_file(&db).unwrap();
    fs::rename(&moved, &db).unwrap();
    assert_eq!(
        outcome_to_projected(host.http(call_for(&native.request, None)).await).status,
        200
    );
    input.write_all(b"malformed\n").await.unwrap();
    assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("null"));
    unavailable(host, &native.request).await;
    process.assert_files_unchanged();
    process.graceful_shutdown().await;
    drop(input);
    assert!(python.wait().await.unwrap().success());
    assert!(!root.exists());
}
