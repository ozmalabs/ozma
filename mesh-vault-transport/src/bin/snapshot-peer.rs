#![forbid(unsafe_code)]

#[cfg(unix)]
fn main() -> std::io::Result<()> {
    mesh_vault_transport_trial::snapshot_peer_main()
}

#[cfg(not(unix))]
fn main() {
    std::process::exit(1);
}
