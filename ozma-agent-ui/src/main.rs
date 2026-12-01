use anyhow::Result;
use clap::Parser;
use tracing::info;
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

use ozma_agent_ui::app::{OzmaApp, UiConfig};

/// CLI arguments for the Ozma Agent UI.
#[derive(Parser, Debug)]
#[command(author, version, about = "Ozma Agent Manager GUI", long_about = None)]
struct Args {
    /// URL of the local Ozma Agent API to connect to.
    #[arg(long, env = "OZMA_AGENT_URL", default_value = "http://localhost:7381")]
    agent_url: String,

    /// Optional bearer token for authenticating with the local Ozma Agent API.
    #[arg(long, env = "OZMA_AGENT_TOKEN")]
    token: Option<String>,

    /// Polling interval in seconds.
    #[arg(long, default_value_t = 5)]
    poll_interval_secs: u64,

    /// Run in headless mode without opening a native GUI window.
    #[arg(long)]
    headless: bool,
}

fn main() -> Result<()> {
    tracing_subscriber::registry()
        .with(fmt::layer())
        .with(EnvFilter::from_default_env().add_directive(tracing::Level::INFO.into()))
        .init();

    let args = Args::parse();
    let config = UiConfig {
        agent_url: args.agent_url,
        bearer_token: args.token,
        poll_interval_secs: args.poll_interval_secs,
        headless: args.headless || cfg!(feature = "headless"),
    };

    info!(agent_url = %config.agent_url, headless = config.headless, "Starting Ozma Agent UI");

    let mut app = OzmaApp::new(config.clone())?;

    if config.headless {
        app.trigger_poll();
        std::thread::sleep(std::time::Duration::from_millis(100));
        app.process_events();
        info!(status = ?app.tray_status(), "Headless check complete");
        return Ok(());
    }

    let native_options = eframe::NativeOptions::default();
    eframe::run_native(
        "Ozma Agent Manager",
        native_options,
        Box::new(|_cc| Ok(Box::new(app))),
    )
    .map_err(|e| anyhow::anyhow!(e.to_string()))?;

    Ok(())
}
