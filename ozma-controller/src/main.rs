// SPDX-License-Identifier: AGPL-3.0-only
//! `ozma-controller`: see the crate README.

use clap::Parser;
use ozma_controller::Config;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let config = Config::parse();
    // `start` runs on the main thread, which lives until exit: the worker
    // it spawns is tied to that thread by PR_SET_PDEATHSIG.
    let controller = ozma_controller::start(config).await?;
    controller.run_until(shutdown_signal()).await
}

async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}
