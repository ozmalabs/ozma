// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Loopback-only authenticated media proxy for local players.
//!
//! The player receives a capability URL on `127.0.0.1` and never sees the
//! controller bearer token or a content ticket. The proxy attaches the
//! in-memory credential only when forwarding to the fixed controller origin
//! and only for the selected direct content or selected HLS session. It never
//! forwards player-supplied `Authorization` or `Cookie` headers and never
//! follows redirects.

use crate::api::{ApiClient, ApiError};
use crate::util::random_hex;
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use url::Url;

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_PLAYLIST_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
enum ProxyScope {
    Unset,
    Direct {
        path: String,
        query: Option<String>,
    },
    Hls {
        session_id: String,
    },
}

impl ProxyScope {
    fn allows(&self, path: &str, query: Option<&str>) -> bool {
        match self {
            ProxyScope::Unset => false,
            ProxyScope::Direct {
                path: expected,
                query: expected_query,
            } => path == expected && query == expected_query.as_deref(),
            ProxyScope::Hls { session_id } => {
                let prefix = format!("/api/v1/media/hls/{session_id}/");
                path.strip_prefix(&prefix)
                    .map(|asset| validate_hls_asset(asset).is_ok())
                    .unwrap_or(false)
            }
        }
    }
}

pub struct AuthProxy {
    addr: SocketAddr,
    prefix: String,
    base_url: String,
    scope: Arc<Mutex<ProxyScope>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl fmt::Debug for AuthProxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthProxy")
            .field("addr", &self.addr)
            .field("base_url", &self.base_url)
            .finish()
    }
}

impl AuthProxy {
    pub fn start(api: Arc<ApiClient>) -> Result<Self, ApiError> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| ApiError::Transport(format!("cannot bind media proxy: {e}")))?;
        let addr = listener
            .local_addr()
            .map_err(|e| ApiError::Transport(format!("cannot read media proxy address: {e}")))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| ApiError::Transport(format!("cannot configure media proxy: {e}")))?;
        let prefix = random_hex(16);
        let base_url = format!("http://127.0.0.1:{}/{}", addr.port(), prefix);
        let scope = Arc::new(Mutex::new(ProxyScope::Unset));
        let scope_for_thread = scope.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_thread = stop.clone();
        let prefix_for_thread = prefix.clone();
        let base_for_thread = base_url.clone();
        let handle = thread::Builder::new()
            .name("ozma-media-proxy".into())
            .spawn(move || {
                accept_loop(
                    listener,
                    api,
                    prefix_for_thread,
                    base_for_thread,
                    scope_for_thread,
                    stop_for_thread,
                );
            })
            .map_err(|e| ApiError::Transport(format!("cannot start media proxy: {e}")))?;
        Ok(Self {
            addr,
            prefix,
            base_url,
            scope,
            stop,
            handle: Some(handle),
        })
    }

    /// Translate an authenticated controller-relative media URL into the
    /// loopback capability URL handed to mpv. The proxy is narrowed to that
    /// exact direct content path or that exact HLS session; every other offer
    /// or session is refused.
    pub fn url_for_media_path(&self, media_url: &str, api: &ApiClient) -> Result<String, ApiError> {
        let normalized = api.media_path_only(media_url)?;
        let origin = Url::parse(api.origin())
            .map_err(|_| ApiError::InvalidMediaUrl("controller origin is not valid".into()))?;
        let upstream = origin.join(&normalized).map_err(|_| {
            ApiError::InvalidMediaUrl("media URL is not valid".into())
        })?;
        validate_controller_url(&upstream, api.origin())
            .map_err(ApiError::InvalidMediaUrl)?;
        validate_upstream_path(upstream.path()).map_err(ApiError::InvalidMediaUrl)?;
        if let Some(query) = upstream.query() {
            validate_query(query).map_err(ApiError::InvalidMediaUrl)?;
        }
        let next_scope =
            scope_for_media_path(upstream.path(), upstream.query().map(str::to_string))
                .map_err(ApiError::InvalidMediaUrl)?;
        {
            let mut scope = self.scope.lock().unwrap_or_else(|e| e.into_inner());
            *scope = next_scope;
        }
        let mut path_and_query = upstream.path().to_string();
        if let Some(query) = upstream.query() {
            path_and_query.push('?');
            path_and_query.push_str(query);
        }
        Ok(format!("{}{}", self.base_url, path_and_query))
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }
}

impl Drop for AuthProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake any accept loop wait promptly.
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn accept_loop(
    listener: TcpListener,
    api: Arc<ApiClient>,
    prefix: String,
    base_url: String,
    scope: Arc<Mutex<ProxyScope>>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                let api = api.clone();
                let prefix = prefix.clone();
                let base_url = base_url.clone();
                let scope = scope.clone();
                let stop = stop.clone();
                let _ = thread::Builder::new()
                    .name("ozma-media-proxy-conn".into())
                    .spawn(move || {
                        if stop.load(Ordering::SeqCst) {
                            return;
                        }
                        let _ = handle_connection(stream, &api, &prefix, &base_url, &scope);
                    });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    api: &ApiClient,
    prefix: &str,
    base_url: &str,
    scope: &Arc<Mutex<ProxyScope>>,
) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(120)));
    let cloned = stream.try_clone()?;
    let mut reader = BufReader::new(cloned);
    let mut header_bytes = 0usize;

    let mut request_line = String::new();
    let read = reader.read_line(&mut request_line)?;
    if read == 0 {
        return Ok(());
    }
    header_bytes += read;
    if header_bytes > MAX_HEADER_BYTES || !request_line.ends_with('\n') {
        return write_simple(&mut stream, 400, "Bad Request", "bad request");
    }
    let parts: Vec<&str> = request_line.trim_end_matches(['\r', '\n']).split(' ').collect();
    if parts.len() != 3 {
        return write_simple(&mut stream, 400, "Bad Request", "bad request");
    }
    let method = parts[0];
    let target = parts[1];
    let version = parts[2];
    if !matches!(method, "GET" | "HEAD") || !version.starts_with("HTTP/1.") {
        return write_simple(&mut stream, 405, "Method Not Allowed", "method not allowed");
    }
    if target.is_empty()
        || target
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '#')
    {
        return write_simple(&mut stream, 400, "Bad Request", "bad request");
    }

    let mut range: Option<String> = None;
    let mut if_range: Option<String> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        header_bytes += n;
        if header_bytes > MAX_HEADER_BYTES {
            return write_simple(&mut stream, 400, "Bad Request", "headers too large");
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            match name.as_str() {
                "range" => range = Some(value.to_string()),
                "if-range" => if_range = Some(value.to_string()),
                // Everything else (including Authorization, Cookie, Host) is
                // deliberately ignored.
                _ => {}
            }
        }
    }

    let expected_prefix = format!("/{prefix}/");
    if !target.starts_with(&expected_prefix) {
        return write_simple(&mut stream, 403, "Forbidden", "forbidden");
    }
    let path_and_query = &target[expected_prefix.len() - 1..];
    if !path_and_query.starts_with('/') {
        return write_simple(&mut stream, 403, "Forbidden", "forbidden");
    }
    let (path, query) = match path_and_query.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path_and_query, None),
    };
    if validate_upstream_path(path).is_err()
        || query.map(|q| validate_query(q).is_err()).unwrap_or(false)
        || !(path.starts_with("/api/v1/media/offers/")
            || path.starts_with("/api/v1/media/hls/"))
    {
        return write_simple(&mut stream, 403, "Forbidden", "forbidden");
    }
    let active_scope = scope
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if !active_scope.allows(path, query) {
        return write_simple(&mut stream, 403, "Forbidden", "forbidden");
    }

    let response = match api.stream_media(path_and_query, range.as_deref(), if_range.as_deref()) {
        Ok(response) => response,
        Err(ApiError::Http { status, detail }) => {
            return write_simple(
                &mut stream,
                status,
                reason_phrase(status),
                &detail,
            );
        }
        Err(ApiError::Unauthorized) => {
            return write_simple(&mut stream, 401, "Unauthorized", "unauthorized");
        }
        Err(_) => {
            return write_simple(&mut stream, 502, "Bad Gateway", "upstream failed");
        }
    };

    let status = response.status().as_u16();
    if (300..400).contains(&status) {
        return write_simple(&mut stream, 502, "Bad Gateway", "redirect refused");
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let content_length = response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    let content_range = response
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    let accept_ranges = response
        .headers()
        .get(reqwest::header::ACCEPT_RANGES)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    let etag = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    let cache_control = response
        .headers()
        .get(reqwest::header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());

    let path_only = path;
    let is_playlist = content_type.to_ascii_lowercase().contains("mpegurl")
        || path_only.to_ascii_lowercase().ends_with(".m3u8");

    if is_playlist && method == "GET" {
        let mut body = Vec::new();
        response.take(MAX_PLAYLIST_BYTES as u64 + 1).read_to_end(&mut body)?;
        if body.len() > MAX_PLAYLIST_BYTES {
            return write_simple(&mut stream, 502, "Bad Gateway", "playlist too large");
        }
        let original = match std::str::from_utf8(&body) {
            Ok(text) => text,
            Err(_) => {
                return write_simple(&mut stream, 502, "Bad Gateway", "playlist is not valid UTF-8");
            }
        };
        let origin = api.origin();
        let playlist_base = match Url::parse(origin)
            .and_then(|base| base.join(path_and_query).map_err(|_| url::ParseError::EmptyHost))
        {
            Ok(base) => base,
            Err(_) => {
                return write_simple(&mut stream, 502, "Bad Gateway", "invalid playlist base URL");
            }
        };
        let payload = match rewrite_playlist_body(
            original,
            &playlist_base,
            origin,
            base_url,
            &active_scope,
        ) {
            Ok(payload) => payload,
            Err(_) => {
                return write_simple(&mut stream, 502, "Bad Gateway", "unsafe playlist URL");
            }
        };
        let mut head = format!(
            "HTTP/1.1 {status} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
            reason_phrase(status),
            content_type,
            payload.len()
        );
        if let Some(value) = cache_control {
            head.push_str(&format!("Cache-Control: {value}\r\n"));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes())?;
        stream.write_all(payload.as_bytes())?;
        let _ = stream.flush();
        return Ok(());
    }

    let mut head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {}\r\n",
        reason_phrase(status),
        content_type
    );
    if let Some(value) = content_length {
        head.push_str(&format!("Content-Length: {value}\r\n"));
    }
    if let Some(value) = content_range {
        head.push_str(&format!("Content-Range: {value}\r\n"));
    }
    if let Some(value) = accept_ranges {
        head.push_str(&format!("Accept-Ranges: {value}\r\n"));
    }
    if let Some(value) = etag {
        head.push_str(&format!("ETag: {value}\r\n"));
    }
    if let Some(value) = cache_control {
        head.push_str(&format!("Cache-Control: {value}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    if method == "HEAD" {
        let _ = stream.flush();
        return Ok(());
    }
    let mut body = response;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        match body.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&buffer[..n]).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let _ = stream.flush();
    Ok(())
}

fn scope_for_media_path(path: &str, query: Option<String>) -> Result<ProxyScope, String> {
    if let Some(rest) = path.strip_prefix("/api/v1/media/offers/") {
        if let Some(offer) = rest.strip_suffix("/content") {
            if !offer.is_empty()
                && !offer.contains('/')
                && validate_path_segment(offer).is_ok()
            {
                return Ok(ProxyScope::Direct {
                    path: path.to_string(),
                    query,
                });
            }
        }
        return Err("media URL is not a selected offer content path".into());
    }
    if let Some(rest) = path.strip_prefix("/api/v1/media/hls/") {
        let Some((session_id, asset)) = rest.split_once('/') else {
            return Err("HLS media URL does not identify a session asset".into());
        };
        if !is_safe_session_id(session_id) {
            return Err("HLS media URL has an unsafe session identifier".into());
        }
        validate_hls_asset(asset)?;
        return Ok(ProxyScope::Hls {
            session_id: session_id.to_string(),
        });
    }
    Err("media URL is outside the media delivery routes".into())
}

fn is_safe_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id.len() <= 128
        && session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn validate_hls_asset(asset: &str) -> Result<(), String> {
    if asset.is_empty() || asset.starts_with('/') || asset.ends_with('/') {
        return Err("HLS asset path is unsafe".into());
    }
    for segment in asset.split('/') {
        validate_path_segment(segment)?;
    }
    Ok(())
}

fn validate_upstream_path(path: &str) -> Result<(), String> {
    if !path.starts_with('/')
        || path.contains("//")
        || path.contains('\\')
        || path.contains('#')
        || path.contains("://")
    {
        return Err("media URL contains an unsafe path".into());
    }
    let mut segments = 0usize;
    for segment in path.split('/').skip(1) {
        validate_path_segment(segment)?;
        segments += 1;
    }
    if segments == 0 {
        return Err("media URL path is empty".into());
    }
    Ok(())
}

fn validate_path_segment(segment: &str) -> Result<(), String> {
    if segment.is_empty() || segment == "." || segment == ".." {
        return Err("media URL contains an unsafe path segment".into());
    }
    validate_percent_encoding(segment, true)
}

fn validate_percent_encoding(value: &str, reject_encoded_dot: bool) -> Result<(), String> {
    let bytes = value.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            if i + 2 >= bytes.len() {
                return Err("media URL contains malformed percent-encoding".into());
            }
            let hi = hex_value(bytes[i + 1])?;
            let lo = hex_value(bytes[i + 2])?;
            let decoded = (hi << 4) | lo;
            let unsafe_decoded = decoded <= 0x20
                || decoded >= 0x7f
                || matches!(decoded, b'/' | b'\\' | b'#' | b'%' | b'"' | b'?')
                || (reject_encoded_dot && decoded == b'.');
            if unsafe_decoded {
                return Err("media URL contains unsafe percent-encoding".into());
            }
            i += 3;
        } else {
            if b <= 0x20
                || b >= 0x7f
                || matches!(b, b'/' | b'\\' | b'#' | b'"' | b'?')
            {
                return Err("media URL contains unsafe characters".into());
            }
            i += 1;
        }
    }
    Ok(())
}

fn validate_query(query: &str) -> Result<(), String> {
    if query.is_empty() || query.contains("://") {
        return Err("media URL contains an unsafe query".into());
    }
    let bytes = query.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            if i + 2 >= bytes.len() {
                return Err("media URL query contains malformed percent-encoding".into());
            }
            let hi = hex_value(bytes[i + 1])?;
            let lo = hex_value(bytes[i + 2])?;
            let decoded = (hi << 4) | lo;
            if decoded <= 0x20
                || decoded >= 0x7f
                || matches!(decoded, b'#' | b'\\' | b'"')
            {
                return Err("media URL query contains unsafe percent-encoding".into());
            }
            i += 3;
        } else {
            if b <= 0x20 || b >= 0x7f || matches!(b, b'#' | b'\\' | b'"') {
                return Err("media URL query contains unsafe characters".into());
            }
            i += 1;
        }
    }
    Ok(())
}

fn hex_value(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err("media URL contains malformed percent-encoding".into()),
    }
}

fn validate_controller_url(url: &Url, expected_origin: &str) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err("media URL must use http or https".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("media URL must not contain credentials".into());
    }
    if url.fragment().is_some() {
        return Err("media URL must not contain a fragment".into());
    }
    if url.origin().ascii_serialization() != expected_origin {
        return Err("media URL points outside the configured controller origin".into());
    }
    Ok(())
}

fn rewrite_playlist_body(
    original: &str,
    base: &Url,
    origin: &str,
    local_base: &str,
    scope: &ProxyScope,
) -> Result<String, String> {
    let rewritten = original
        .lines()
        .map(|line| rewrite_playlist_line(line, base, origin, local_base, scope))
        .collect::<Result<Vec<_>, String>>()?
        .join("\n");
    if original.ends_with('\n') {
        Ok(format!("{rewritten}\n"))
    } else {
        Ok(rewritten)
    }
}

fn rewrite_playlist_line(
    line: &str,
    base: &Url,
    origin: &str,
    local_base: &str,
    scope: &ProxyScope,
) -> Result<String, String> {
    if line.chars().any(char::is_control) {
        return Err("playlist line contains control characters".into());
    }
    if line.starts_with('#') {
        return rewrite_tag_line(line, base, origin, local_base, scope);
    }
    if line.trim().is_empty() {
        return Ok(line.to_string());
    }
    if line != line.trim() {
        return Err("playlist URI line has ambiguous whitespace".into());
    }
    rewrite_playlist_reference(line, base, origin, local_base, scope)
}

fn rewrite_tag_line(
    line: &str,
    base: &Url,
    origin: &str,
    local_base: &str,
    scope: &ProxyScope,
) -> Result<String, String> {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut last_copied = 0usize;
    let mut i = 0usize;
    let mut in_quotes = false;
    let mut uri_attributes = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_quotes {
            if b == b'"' {
                in_quotes = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_quotes = true;
            i += 1;
            continue;
        }
        match uri_token_at(bytes, i) {
            Some(UriToken::Malformed) => {
                return Err("playlist contains a malformed URI attribute".into());
            }
            Some(UriToken::Attribute(value_start)) => {
                uri_attributes += 1;
                if uri_attributes > 1 {
                    return Err("playlist tag contains duplicate URI attributes".into());
                }
                if bytes.get(value_start) != Some(&b'"') {
                    return Err("playlist URI attribute must be quoted".into());
                }
                let mut close = None;
                let mut j = value_start + 1;
                while j < bytes.len() {
                    if bytes[j] == b'"' {
                        close = Some(j);
                        break;
                    }
                    if bytes[j] == b'\\' {
                        return Err("playlist URI attribute contains an unsafe escape".into());
                    }
                    j += 1;
                }
                let Some(close) = close else {
                    return Err("playlist URI attribute is unterminated".into());
                };
                if let Some(&after) = bytes.get(close + 1) {
                    if after != b',' {
                        return Err("playlist URI attribute has unsafe trailing data".into());
                    }
                }
                let value = &line[value_start + 1..close];
                let rewritten =
                    rewrite_playlist_reference(value, base, origin, local_base, scope)?;
                out.push_str(&line[last_copied..value_start + 1]);
                out.push_str(&rewritten);
                last_copied = close;
                i = close + 1;
                continue;
            }
            None => {}
        }
        i += 1;
    }
    if in_quotes {
        return Err("playlist tag has an unterminated quoted attribute".into());
    }
    if last_copied == 0 {
        return Ok(line.to_string());
    }
    out.push_str(&line[last_copied..]);
    Ok(out)
}

enum UriToken {
    Attribute(usize),
    Malformed,
}

fn uri_token_at(bytes: &[u8], i: usize) -> Option<UriToken> {
    if i + 3 > bytes.len() || !bytes[i..i + 3].eq_ignore_ascii_case(b"URI") {
        return None;
    }
    if i > 0 && is_attribute_name_byte(bytes[i - 1]) {
        return None;
    }
    match bytes.get(i + 3) {
        Some(&b'=') => Some(UriToken::Attribute(i + 4)),
        Some(&b) if !is_attribute_name_byte(b) => Some(UriToken::Malformed),
        _ => None,
    }
}

fn is_attribute_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}

fn rewrite_playlist_reference(
    reference: &str,
    base: &Url,
    origin: &str,
    local_base: &str,
    scope: &ProxyScope,
) -> Result<String, String> {
    if reference.is_empty()
        || reference.starts_with("//")
        || reference.starts_with('?')
        || reference.bytes().any(|b| {
            b <= 0x20
                || b >= 0x7f
                || matches!(b, b'\\' | b'#' | b'"' | b'<' | b'>')
        })
    {
        return Err("playlist contains an unsafe or ambiguous URL".into());
    }
    let joined = match Url::parse(reference) {
        Ok(url) => {
            if !matches!(url.scheme(), "http" | "https") {
                return Err("playlist URL must use http or https".into());
            }
            url
        }
        Err(_) => base
            .join(reference)
            .map_err(|_| "playlist contains an invalid URL".to_string())?,
    };
    validate_controller_url(&joined, origin)?;
    validate_upstream_path(joined.path())?;
    if let Some(query) = joined.query() {
        validate_query(query)?;
    }
    if !scope.allows(joined.path(), joined.query()) {
        return Err("playlist URL is outside the selected media scope".into());
    }
    let mut path_and_query = joined.path().to_string();
    if let Some(query) = joined.query() {
        path_and_query.push('?');
        path_and_query.push_str(query);
    }
    Ok(format!("{local_base}{path_and_query}"))
}

fn write_simple(stream: &mut TcpStream, status: u16, reason: &str, message: &str) -> std::io::Result<()> {
    let body = format!("{message}\n");
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        206 => "Partial Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        416 => "Range Not Satisfiable",
        422 => "Unprocessable Entity",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hls_scope() -> ProxyScope {
        ProxyScope::Hls {
            session_id: "sess".into(),
        }
    }

    fn master_base() -> Url {
        Url::parse("https://controller.example/api/v1/media/hls/sess/master.m3u8").unwrap()
    }

    #[test]
    fn playlist_rewrite_rewrites_selected_session_relative_absolute_and_uri_attributes() {
        let origin = "https://controller.example";
        let local = "http://127.0.0.1:1234/abc";
        let base = master_base();
        let scope = hls_scope();
        assert_eq!(
            rewrite_playlist_line(
                "https://controller.example/api/v1/media/hls/sess/v0/index.m3u8",
                &base,
                origin,
                local,
                &scope
            )
            .unwrap(),
            "http://127.0.0.1:1234/abc/api/v1/media/hls/sess/v0/index.m3u8"
        );
        assert_eq!(
            rewrite_playlist_line("v0/index.m3u8", &base, origin, local, &scope).unwrap(),
            "http://127.0.0.1:1234/abc/api/v1/media/hls/sess/v0/index.m3u8"
        );

        let variant_base =
            Url::parse("https://controller.example/api/v1/media/hls/sess/v0/index.m3u8").unwrap();
        assert_eq!(
            rewrite_playlist_line("segment_00000.ts", &variant_base, origin, local, &scope)
                .unwrap(),
            "http://127.0.0.1:1234/abc/api/v1/media/hls/sess/v0/segment_00000.ts"
        );

        let media = "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"English\",URI=\"https://controller.example/api/v1/media/hls/sess/audio/index.m3u8\"";
        assert_eq!(
            rewrite_playlist_line(media, &base, origin, local, &scope).unwrap(),
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"English\",URI=\"http://127.0.0.1:1234/abc/api/v1/media/hls/sess/audio/index.m3u8\""
        );
        assert_eq!(
            rewrite_playlist_line(
                "#EXT-X-KEY:METHOD=AES-128,URI=\"v0/key.bin\"",
                &base,
                origin,
                local,
                &scope
            )
            .unwrap(),
            "#EXT-X-KEY:METHOD=AES-128,URI=\"http://127.0.0.1:1234/abc/api/v1/media/hls/sess/v0/key.bin\""
        );
        assert_eq!(
            rewrite_playlist_line(
                "#EXT-X-MAP:URI=\"/api/v1/media/hls/sess/v0/init.mp4\"",
                &base,
                origin,
                local,
                &scope
            )
            .unwrap(),
            "#EXT-X-MAP:URI=\"http://127.0.0.1:1234/abc/api/v1/media/hls/sess/v0/init.mp4\""
        );
    }

    #[test]
    fn playlist_rewrite_fails_closed_for_external_non_http_ambiguous_and_unsafe_inputs() {
        let origin = "https://controller.example";
        let local = "http://127.0.0.1:1234/abc";
        let base = master_base();
        let scope = hls_scope();

        for line in [
            "https://other.example/api/v1/media/hls/sess/v0/index.m3u8",
            "//controller.example/api/v1/media/hls/sess/v0/index.m3u8",
            "file:///api/v1/media/hls/sess/v0/index.m3u8",
            "data:text/plain,hello",
            "ftp://controller.example/api/v1/media/hls/sess/v0/index.m3u8",
            "https://user@controller.example/api/v1/media/hls/sess/v0/index.m3u8",
            "https://controller.example/api/v1/media/hls/other/master.m3u8",
            "../../offers/other/content",
            "v0/%2e%2e/%2e%2e/offers/other/content",
            "v0\\index.m3u8",
            " v0/index.m3u8",
            "v0/index.m3u8 ",
            "v0/index.m3u8#fragment",
            "#EXT-X-MEDIA:TYPE=AUDIO,URI=\"https://other.example/audio.m3u8\"",
            "#EXT-X-KEY:METHOD=AES-128,URI=key.bin",
            "#EXT-X-KEY:METHOD=AES-128,URI=\"v0/key.bin",
            "#EXT-X-KEY:URI=\"v0/a.bin\",URI=\"v0/b.bin\"",
            "#EXT-X-KEY:URI=\"v0/a.bin\"junk",
            "#EXT-X-KEY:URI =\"v0/a.bin\"",
            "#EXT-X-KEY:METHOD=AES-128,URI=\"file:///etc/passwd\"",
        ] {
            assert!(
                rewrite_playlist_line(line, &base, origin, local, &scope).is_err(),
                "expected fail-closed for {line:?}"
            );
        }
    }

    #[test]
    fn proxy_scope_constrains_direct_content_and_hls_session_paths() {
        let direct = ProxyScope::Direct {
            path: "/api/v1/media/offers/offer%3Aselected/content".into(),
            query: None,
        };
        assert!(direct.allows("/api/v1/media/offers/offer%3Aselected/content", None));
        assert!(!direct.allows("/api/v1/media/offers/offer%3Aother/content", None));
        assert!(!direct.allows("/api/v1/media/offers/offer%3Aselected/content", Some("x=1")));
        assert!(!direct.allows("/api/v1/media/hls/sess/master.m3u8", None));

        let hls = hls_scope();
        assert!(hls.allows("/api/v1/media/hls/sess/master.m3u8", None));
        assert!(hls.allows("/api/v1/media/hls/sess/v0/index.m3u8", None));
        assert!(hls.allows("/api/v1/media/hls/sess/v0/segment_00000.ts", None));
        assert!(!hls.allows("/api/v1/media/hls/other/master.m3u8", None));
        assert!(!hls.allows("/api/v1/media/hls/sess/../other/master.m3u8", None));
        assert!(!hls.allows("/api/v1/media/hls/sess", None));
        assert!(!hls.allows("/api/v1/media/offers/offer%3Aselected/content", None));

        assert_eq!(
            scope_for_media_path(
                "/api/v1/media/offers/offer%3Aselected/content",
                None
            )
            .unwrap(),
            direct
        );
        assert!(scope_for_media_path("/api/v1/media/offers/offer%3Aselected/tracks", None).is_err());
        assert!(scope_for_media_path("/api/v1/media/offers/offer%3Aselected/content/extra", None).is_err());
        assert!(scope_for_media_path("/api/v1/media/hls/sess/master.m3u8", None).is_ok());
        assert!(scope_for_media_path("/api/v1/media/hls/sess", None).is_err());
        assert!(scope_for_media_path("/api/v1/media/hls/../master.m3u8", None).is_err());
        assert_eq!(ProxyScope::Unset.allows("/api/v1/media/hls/sess/master.m3u8", None), false);
    }
}
