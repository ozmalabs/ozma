// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::Server;
use std::{env, fs::File, io::Read, net::IpAddr};

pub(super) fn token() -> Result<Option<String>, String> {
    let value = match (
        env::var_os("OZMA_SCREEN_TOKEN"),
        env::var_os("OZMA_SCREEN_TOKEN_FILE"),
    ) {
        (None, None) => return Ok(None),
        (Some(_), Some(_)) => return Err("Set only one screen token source".into()),
        (Some(value), None) => value.into_string().map_err(|_| "Invalid screen token")?,
        (None, Some(path)) => {
            let file = File::open(path).map_err(|_| "Cannot open screen token file")?;
            let meta = file
                .metadata()
                .map_err(|_| "Cannot inspect screen token file")?;
            if !meta.is_file() {
                return Err("Expected a regular screen token file".into());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o077 != 0 {
                    return Err("Screen token file must be private (mode 0600 or 0400)".into());
                }
            }
            let mut text = String::new();
            file.take(4097)
                .read_to_string(&mut text)
                .map_err(|_| "Cannot read screen token file")?;
            text
        }
    };
    if value.len() > 4096
        || value.trim().is_empty()
        || value
            .trim()
            .bytes()
            .any(|b| !b.is_ascii_graphic() && b != b' ')
    {
        return Err("Invalid screen token".into());
    }
    Ok(Some(value.trim().to_owned()))
}

pub(super) fn prepare(
    url: &str,
    id: &str,
    token: Option<&str>,
) -> Result<(Server, String), String> {
    let invalid = "Expected wss://host[:port]/path without credentials, query or fragment";
    let secure = url.starts_with("wss://");
    let rest = url
        .strip_prefix("wss://")
        .or_else(|| url.strip_prefix("ws://"))
        .ok_or(invalid)?;
    if rest.contains(['?', '#', '\\']) || url.parse::<tungstenite::http::Uri>().is_err() {
        return Err(invalid.into());
    }
    let authority = rest.split('/').next().ok_or(invalid)?;
    let server = Server::new(format!("https://{authority}"))?;
    let host = server.authority.host().trim_matches(['[', ']']);
    let local = host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    if !local && !secure {
        return Err("Plain WebSockets require loopback".into());
    }
    if !local && token.is_none() {
        return Err("Set OZMA_SCREEN_TOKEN or OZMA_SCREEN_TOKEN_FILE".into());
    }
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
    {
        return Err("Invalid display device ID".into());
    }
    let mut frame = serde_json::json!({
        "type":"register", "device_id":id, "name":"Ozma Native Display",
        "width":1280, "height":720, "protocol":"protobuf", "wire_format":"protobuf",
        "capabilities":["label","text","number","bar","gauge","sparkline","vu_meter","protobuf"],
        "action_receipts":true,"display":crate::capabilities::offer()
    });
    if let Some(value) = token {
        frame["token"] = value.into();
    }
    Ok((server, frame.to_string()))
}

#[test]
fn rejects_unsafe_display_endpoints() {
    for url in [
        "ws://example.org/",
        "ws://localhost.example.org",
        "wss://a@host",
        "wss://host/?token=x",
        "wss://host/#x",
        "https://host",
    ] {
        assert!(prepare(url, "panel", Some("test")).is_err());
    }
    assert!(prepare("wss://example.org/", "panel", None).is_err());
    assert!(prepare("wss://example.org/screens", "panel", Some("test")).is_ok());
    for url in ["ws://127.0.0.1:7391/", "ws://[::1]/", "ws://localhost"] {
        let (_, frame) = prepare(url, "panel", None).unwrap();
        assert!(serde_json::from_str::<serde_json::Value>(&frame)
            .unwrap()
            .get("token")
            .is_none());
    }
}
