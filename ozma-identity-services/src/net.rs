// SPDX-License-Identifier: AGPL-3.0-only
//! identity-services: copied unchanged (below this note) from `ozma-mesh-connect/src/net.rs`
//! (branch controller-migration/r-mesh-connect, commit 4929e3b60, sha256 of
//! that copy `da1a9669…`). Its own provenance follows.
//!
//! Outbound HTTP this capability opens itself, each under a declared
//! `network` lease: Ozma Connect (`connect-api`) and peer controllers
//! (`peer-controllers`). Adapted from `ozma-observability/src/net.rs`
//! (commit aec270d8d): one request per connection, HTTP/1.1, no redirects,
//! no proxy from the environment, rustls with the aws-lc-rs provider and the
//! Mozilla roots for `https`. The TCP probe is dropped.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

/// Why a request failed, named after the httpx exception the legacy code saw
/// (used in `Supervisor unreachable: <name>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    /// No `http://` or `https://` scheme (httpx `UnsupportedProtocol`).
    UnsupportedProtocol,
    /// The URL has no usable host or port (httpx `InvalidURL`).
    InvalidUrl,
    /// TCP or TLS connection failed (httpx `ConnectError`).
    Connect,
    /// The deadline passed (httpx `*Timeout`).
    Timeout,
    /// The peer broke HTTP (httpx `RemoteProtocolError`).
    Protocol,
    /// Reading the body failed (httpx `ReadError`).
    Read,
    /// The body exceeded the caller's bound.
    TooLarge,
}

impl NetError {
    /// The httpx exception class name.
    pub fn httpx_name(&self) -> &'static str {
        match self {
            NetError::UnsupportedProtocol => "UnsupportedProtocol",
            NetError::InvalidUrl => "InvalidURL",
            NetError::Connect => "ConnectError",
            NetError::Timeout => "ReadTimeout",
            NetError::Protocol => "RemoteProtocolError",
            NetError::Read | NetError::TooLarge => "ReadError",
        }
    }

    /// `str(exc)` of the httpx exception where it is stable.
    pub fn httpx_message(&self) -> String {
        match self {
            NetError::UnsupportedProtocol => "Request URL is missing an 'http://' or 'https://' protocol.".into(),
            NetError::Connect => "All connection attempts failed".into(),
            NetError::Timeout => "timed out".into(),
            other => other.httpx_name().into(),
        }
    }
}

/// A parsed `http(s)://host[:port]/path?query` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    /// Path and query, starting with `/`.
    pub target: String,
}

impl Url {
    pub fn parse(raw: &str) -> Result<Url, NetError> {
        let raw = raw.trim();
        let (tls, rest) = if let Some(r) = strip_prefix_ci(raw, "https://") {
            (true, r)
        } else if let Some(r) = strip_prefix_ci(raw, "http://") {
            (false, r)
        } else {
            return Err(NetError::UnsupportedProtocol);
        };
        let (authority, target) = match rest.find(['/', '?', '#']) {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let target = target.split('#').next().unwrap_or("/");
        let target = if target.starts_with('?') { format!("/{target}") } else { target.to_string() };
        let authority = authority.rsplit('@').next().unwrap_or(authority);
        let (host, port) = if let Some(h) = authority.strip_prefix('[') {
            let (h, p) = h.split_once(']').ok_or(NetError::InvalidUrl)?;
            (h.to_string(), p.strip_prefix(':').unwrap_or(""))
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) => (h.to_string(), p),
                None => (authority.to_string(), ""),
            }
        };
        if host.is_empty() || target.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(NetError::InvalidUrl);
        }
        let port = if port.is_empty() {
            if tls { 443 } else { 80 }
        } else {
            port.parse().map_err(|_| NetError::InvalidUrl)?
        };
        Ok(Url { tls, host, port, target })
    }

    /// Scheme, host and port, for logs and redacted displays.
    pub fn origin(&self) -> String {
        let scheme = if self.tls { "https" } else { "http" };
        let default = if self.tls { 443 } else { 80 };
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        if self.port == default {
            format!("{scheme}://{host}")
        } else {
            format!("{scheme}://{host}:{}", self.port)
        }
    }

    fn host_header(&self) -> String {
        let default = if self.tls { 443 } else { 80 };
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        if self.port == default { host } else { format!("{host}:{}", self.port) }
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// An HTTP answer.
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

pub fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("aws-lc-rs supports the default TLS versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
            Arc::new(config)
        })
        .clone()
}

/// Wrap a connected stream in TLS for `host`.
pub async fn tls_wrap<S>(stream: S, host: &str) -> Result<tokio_rustls::client::TlsStream<S>, NetError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|_| NetError::InvalidUrl)?;
    tokio_rustls::TlsConnector::from(tls_config())
        .connect(name, stream)
        .await
        .map_err(|_| NetError::Connect)
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// One request; the whole exchange (connect, headers, body) must finish
/// within `timeout`, and a body over `max_body` bytes fails.
pub async fn request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Bytes,
    timeout: Duration,
    max_body: usize,
) -> Result<Answer, NetError> {
    let url = Url::parse(url)?;
    match tokio::time::timeout(timeout, exchange(method, &url, headers, body, max_body)).await {
        Ok(r) => r,
        Err(_) => Err(NetError::Timeout),
    }
}

async fn exchange(method: &str, url: &Url, headers: &[(&str, &str)], body: Bytes, max_body: usize) -> Result<Answer, NetError> {
    let tcp = TcpStream::connect((url.host.as_str(), url.port)).await.map_err(|_| NetError::Connect)?;
    let io: Box<dyn Io> = if url.tls {
        Box::new(tls_wrap(tcp, &url.host).await?)
    } else {
        Box::new(tcp)
    };
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io))
        .await
        .map_err(|_| NetError::Connect)?;
    tokio::spawn(conn);
    let mut b = hyper::Request::builder()
        .method(method)
        .uri(url.target.as_str())
        .header("host", url.host_header())
        .header("connection", "close");
    for (n, v) in headers {
        b = b.header(*n, *v);
    }
    let req = b.body(Full::new(body)).map_err(|_| NetError::InvalidUrl)?;
    let resp = sender.send_request(req).await.map_err(|_| NetError::Protocol)?;
    let status = resp.status().as_u16();
    let headers = resp
        .headers()
        .iter()
        .filter_map(|(n, v)| Some((n.as_str().to_string(), v.to_str().ok()?.to_string())))
        .collect();
    let body = Limited::new(resp.into_body(), max_body)
        .collect()
        .await
        .map_err(|e| if e.downcast_ref::<http_body_util::LengthLimitError>().is_some() { NetError::TooLarge } else { NetError::Read })?
        .to_bytes();
    Ok(Answer { status, headers, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let u = Url::parse("https://hooks.slack.com/services/T/B/x?y=1#f").unwrap();
        assert_eq!((u.tls, u.host.as_str(), u.port, u.target.as_str()), (true, "hooks.slack.com", 443, "/services/T/B/x?y=1"));
        assert_eq!(u.origin(), "https://hooks.slack.com");
        let u = Url::parse("http://127.0.0.1:8080").unwrap();
        assert_eq!((u.port, u.target.as_str()), (8080, "/"));
        let u = Url::parse("HTTP://[::1]:9/a").unwrap();
        assert_eq!((u.host.as_str(), u.port), ("::1", 9));
        assert_eq!(Url::parse("ftp://x"), Err(NetError::UnsupportedProtocol));
        assert_eq!(Url::parse("x"), Err(NetError::UnsupportedProtocol));
        assert_eq!(Url::parse("http://:80/"), Err(NetError::InvalidUrl));
        assert_eq!(Url::parse("http://h:99999/"), Err(NetError::InvalidUrl));
    }
}
