//! Production entry point for the controller service adapter sidecar.

use std::{
    env,
    fs::{self, File},
    io::Read,
    path::Path,
    process::ExitCode,
    sync::Arc,
};

use ozma_controller_service::{
    adapter_handshake::AdapterWebRtcOptions, adapter_runtime::run_adapter,
    connect_adapter::ConnectAdapterClient, controller_backend::ControllerApiHandler,
};
use ring::signature::Ed25519KeyPair;
use tokio::sync::watch;
use zeroize::Zeroizing;

const MAX_KEY_BYTES: u64 = 128 * 1024;

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(()) => ExitCode::FAILURE,
    }
}

async fn run() -> Result<(), ()> {
    let connect_url = required_env("OZMACONNECT_ADAPTER_API_URL")?;
    let controller_url = required_env("OZMA_CONTROLLER_API_URL")?;
    let adapter_certificate = read_protected_file("OZMACONNECT_ADAPTER_CLIENT_CERT_FILE")?;
    let adapter_private_key = read_protected_file("OZMACONNECT_ADAPTER_CLIENT_KEY_FILE")?;
    let app_signing_key_der = read_protected_file("OZMACONNECT_ADAPTER_SIGNING_KEY_DER_FILE")?;
    let server_ca = optional_protected_file("OZMACONNECT_ADAPTER_SERVER_CA_FILE")?;

    let app_signing_key = Ed25519KeyPair::from_pkcs8(&app_signing_key_der)
        .map_err(|_| startup_error("adapter application signing key is invalid"))?;
    let app_signing_key = Arc::new(app_signing_key);

    let mut identity = Zeroizing::new(Vec::with_capacity(
        adapter_certificate.len() + adapter_private_key.len() + 1,
    ));
    identity.extend_from_slice(&adapter_certificate);
    identity.push(b'\n');
    identity.extend_from_slice(&adapter_private_key);
    let connect = ConnectAdapterClient::new(
        &connect_url,
        &identity,
        server_ca.as_ref().map(|bytes| bytes.as_slice()),
    )
    .map_err(|_| startup_error("Connect adapter mTLS configuration is invalid"))?;
    let connect = Arc::new(connect);
    let handler = Arc::new(
        ControllerApiHandler::new(&controller_url)
            .map_err(|_| startup_error("controller API loopback configuration is invalid"))?,
    );
    let stun_urls = env::var("OZMACONNECT_ADAPTER_STUN_URLS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_owned)
        .collect();
    let udp_port_range = optional_udp_port_range()?;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = shutdown_tx.send(true);
        }
    });

    match run_adapter(
        connect,
        app_signing_key,
        AdapterWebRtcOptions {
            stun_urls,
            udp_port_range,
        },
        handler,
        shutdown_rx,
        None,
    )
    .await
    {
        Ok(()) => Ok(()),
        Err(_) => Err(startup_error("controller service adapter stopped")),
    }
}

fn required_env(name: &str) -> Result<String, ()> {
    env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| startup_error("required adapter configuration is missing"))
}

fn optional_protected_file(name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, ()> {
    match env::var(name) {
        Ok(path) if !path.trim().is_empty() => read_protected_path(Path::new(&path)).map(Some),
        _ => Ok(None),
    }
}

fn optional_udp_port_range() -> Result<Option<(u16, u16)>, ()> {
    let minimum = optional_port("OZMACONNECT_ADAPTER_UDP_PORT_MIN")?;
    let maximum = optional_port("OZMACONNECT_ADAPTER_UDP_PORT_MAX")?;
    match (minimum, maximum) {
        (None, None) => Ok(None),
        (Some(minimum), Some(maximum)) if minimum >= 1024 && maximum >= minimum => {
            Ok(Some((minimum, maximum)))
        }
        _ => Err(startup_error(
            "adapter UDP port range configuration is invalid",
        )),
    }
}

fn optional_port(name: &str) -> Result<Option<u16>, ()> {
    match env::var(name) {
        Ok(value) if value.trim().is_empty() => Ok(None),
        Ok(value) => value
            .parse::<u16>()
            .map(Some)
            .map_err(|_| startup_error("adapter UDP port range configuration is invalid")),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(_) => Err(startup_error(
            "adapter UDP port range configuration is invalid",
        )),
    }
}

fn read_protected_file(name: &str) -> Result<Zeroizing<Vec<u8>>, ()> {
    let path = required_env(name)?;
    read_protected_path(Path::new(&path))
}

fn read_protected_path(path: &Path) -> Result<Zeroizing<Vec<u8>>, ()> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| startup_error("adapter key material could not be read"))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > MAX_KEY_BYTES {
        return Err(startup_error("adapter key material file is invalid"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(startup_error(
                "adapter key material permissions are too broad",
            ));
        }
    }
    let file =
        File::open(path).map_err(|_| startup_error("adapter key material could not be read"))?;
    let opened_metadata = file
        .metadata()
        .map_err(|_| startup_error("adapter key material could not be read"))?;
    if !opened_metadata.is_file() || opened_metadata.len() > MAX_KEY_BYTES {
        return Err(startup_error("adapter key material file is invalid"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if opened_metadata.dev() != metadata.dev()
            || opened_metadata.ino() != metadata.ino()
            || opened_metadata.permissions().mode() & 0o077 != 0
        {
            return Err(startup_error(
                "adapter key material changed or permissions are too broad",
            ));
        }
    }
    let mut contents = Zeroizing::new(Vec::with_capacity(opened_metadata.len() as usize));
    file.take(MAX_KEY_BYTES + 1)
        .read_to_end(&mut contents)
        .map_err(|_| startup_error("adapter key material could not be read"))?;
    if contents.is_empty() || contents.len() as u64 > MAX_KEY_BYTES {
        return Err(startup_error(
            "adapter key material file is empty or too large",
        ));
    }
    Ok(contents)
}

fn startup_error(message: &str) {
    eprintln!("ozma-controller-service: {message}");
}
