// SPDX-License-Identifier: AGPL-3.0-only
//! Driven by gate/int1/verify_focus_latency.sh in a private target directory.

use clap::Parser;
use tokio::io::AsyncWriteExt;
use tokio::signal::unix::{signal, SignalKind};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the isolated INT-1 harness"]
async fn integrated_controller() -> anyhow::Result<()> {
    let args: Vec<String> = serde_json::from_str(&std::env::var("INT1_FOCUS_ARGS")?)?;
    let config = super::Config::try_parse_from(args)?;
    tracing_subscriber::fmt().with_env_filter("info").init();
    let mut term = signal(SignalKind::terminate())?;
    let socket = tokio::net::UnixListener::bind("focus.sock")?;
    let controller = super::start(config).await?;
    let owner = controller.focus.clone();
    let reader = tokio::spawn(async move {
        while let Ok((mut stream, _)) = socket.accept().await {
            let snapshot = serde_json::to_vec(&owner.latency()).unwrap();
            let _ = stream.write_all(&snapshot).await;
        }
    });
    let result = controller
        .run_until(async {
            term.recv().await;
        })
        .await;
    reader.abort();
    std::fs::remove_file("focus.sock")?;
    result
}
