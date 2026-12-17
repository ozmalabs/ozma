// SPDX-License-Identifier: AGPL-3.0-only
//! `ozma-controller`: see the crate README.

use clap::Parser;
use ozma_controller::Config;

fn main() -> anyhow::Result<()> {
    // `ozma-controller state import|export` (C5) runs without the server.
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if args.get(1).is_some_and(|a| a == "state") {
        std::process::exit(ozma_controller::state_migration::main(&args[1..]));
    }
    serve()
}

#[tokio::main]
async fn serve() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let config = Config::parse();
    let controller = ozma_controller::start(config).await?;
    // SIGHUP re-reads the core config and applies capabilities.<id>.implementation.
    let reload = controller.reload_handle();
    tokio::spawn(async move {
        use tokio::signal::unix::{signal, SignalKind};
        let Ok(mut hup) = signal(SignalKind::hangup()) else {
            return;
        };
        while hup.recv().await.is_some() {
            match reload.reload().await {
                Ok(report) => tracing::info!(?report, "capability implementations applied"),
                Err(e) => tracing::error!("reload failed: {e:#}"),
            }
        }
    });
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
