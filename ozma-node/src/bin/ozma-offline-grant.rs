// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Provision a target's offline grant file before starting the node.

use std::path::PathBuf;

use clap::Parser;
use ozma_auth::offline_grant::{FederationBinding, OfflineGrantScope, OfflineGrantStore};

#[derive(Parser)]
#[command(about = "Provision an offline peer grant while the target node is stopped")]
struct Args {
    grant_file: PathBuf,
    id: String,
    scope_json: PathBuf,
    /// Require an isolated view of a specific target/source incarnation and generation.
    #[arg(long)]
    federation_binding: Option<PathBuf>,
    /// Second mandatory source (JSON object with id, scope and binding).
    #[arg(long, requires = "federation_binding")]
    required_partner: Option<PathBuf>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Partner {
    id: String,
    scope: OfflineGrantScope,
    binding: FederationBinding,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let scope: OfflineGrantScope = serde_json::from_reader(std::fs::File::open(args.scope_json)?)?;
    let mut store = OfflineGrantStore::open(args.grant_file)?;
    let now = std::time::UNIX_EPOCH.elapsed()?.as_secs();
    let secret = if let Some(path) = args.federation_binding {
        let binding: FederationBinding = serde_json::from_reader(std::fs::File::open(path)?)?;
        if let Some(path) = args.required_partner {
            let other: Partner = serde_json::from_reader(std::fs::File::open(path)?)?;
            let [first, second] = store.issue_pair(
                [
                    (&args.id, scope, binding),
                    (&other.id, other.scope, other.binding),
                ],
                now,
            )?;
            println!("{}.{first}\n{}.{second}", args.id, other.id);
            return Ok(());
        }
        store.issue_federated(&args.id, scope, binding, now)?
    } else {
        store.issue(&args.id, scope, now)?
    };
    println!("{}.{secret}", args.id);
    Ok(())
}
