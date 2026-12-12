// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Provision a target's offline grant file before starting the node.

use std::path::PathBuf;

use clap::Parser;
use ozma_auth::offline_grant::{OfflineGrantScope, OfflineGrantStore};

#[derive(Parser)]
#[command(about = "Provision an offline peer grant while the target node is stopped")]
struct Args {
    grant_file: PathBuf,
    id: String,
    scope_json: PathBuf,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let scope: OfflineGrantScope = serde_json::from_reader(std::fs::File::open(args.scope_json)?)?;
    let mut store = OfflineGrantStore::open(args.grant_file)?;
    let secret = store.issue(&args.id, scope, std::time::UNIX_EPOCH.elapsed()?.as_secs())?;
    println!("{}.{secret}", args.id);
    Ok(())
}
