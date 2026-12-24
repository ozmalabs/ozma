use std::collections::HashMap;
use std::collections::VecDeque;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::error::{err, Result};

pub const MAX_BODY_BYTES: usize = 64 * 1024;
pub const MAX_OFFLINE_FILE_BYTES: usize = 1024 * 1024;
const MAX_HTTP_HEADER_BYTES: usize = 32 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const IO_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestTarget {
    pub path: String,
    pub query: Vec<(String, String)>,
}

impl RequestTarget {
    pub fn new(path: &str, query: Vec<(&str, &str)>) -> Self {
        Self {
            path: path.to_owned(),
            query: query
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect(),
        }
    }

    pub fn request_uri(&self) -> String {
        if self.query.is_empty() {
            return self.path.clone();
        }
        let query = self
            .query
            .iter()
            .map(|(key, value)| format!("{}={}", encode_component(key), encode_component(value)))
            .collect::<Vec<_>>()
            .join("&");
        format!("{}?{}", self.path, query)
    }
}

fn encode_component(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

pub trait Fetcher {
    fn fetch(&mut self, target: &RequestTarget) -> Result<Value>;
}

pub struct HttpFetcher {
    port: u16,
    max_body_bytes: usize,
}

impl HttpFetcher {
    pub fn new(port: u16, max_body_bytes: usize) -> Result<Self> {
        if port == 0 {
            return Err(err("port must be between 1 and 65535"));
        }
        if max_body_bytes == 0 || max_body_bytes > MAX_BODY_BYTES {
            return Err(err("response byte limit is outside host bounds"));
        }
        Ok(Self {
            port,
            max_body_bytes,
        })
    }

    fn request_once(&self, target: &RequestTarget) -> Result<Vec<u8>> {
        let uri = target.request_uri();
        if !uri.starts_with('/') || uri.contains(['\r', '\n', ' ']) {
            return Err(err("refusing undeclared request target"));
        }
        let address = SocketAddr::from(([127, 0, 0, 1], self.port));
        let mut stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)
            .map_err(|e| err(format!("loopback connection failed: {e}")))?;
        stream
            .set_read_timeout(Some(IO_TIMEOUT))
            .map_err(|e| err(format!("failed to set read timeout: {e}")))?;
        stream
            .set_write_timeout(Some(IO_TIMEOUT))
            .map_err(|e| err(format!("failed to set write timeout: {e}")))?;
        let request = format!(
            "GET {uri} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
            self.port
        );
        stream
            .write_all(request.as_bytes())
            .map_err(|e| err(format!("request write failed: {e}")))?;
        stream
            .flush()
            .map_err(|e| err(format!("request flush failed: {e}")))?;

        let wire_limit = self.max_body_bytes + MAX_HTTP_HEADER_BYTES;
        let mut raw = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            let read = stream
                .read(&mut buffer)
                .map_err(|e| err(format!("response read failed: {e}")))?;
            if read == 0 {
                break;
            }
            raw.extend_from_slice(&buffer[..read]);
            if raw.len() > wire_limit {
                return Err(err("HTTP response exceeds wire size bound"));
            }
            if let Some(header_end) = find_header_end(&raw) {
                let body_start = header_end.1;
                if let Some(length) = content_length_from_head(&raw[..header_end.0])? {
                    if raw.len() >= body_start.saturating_add(length) {
                        break;
                    }
                }
            }
        }
        Ok(raw)
    }
}

impl Fetcher for HttpFetcher {
    fn fetch(&mut self, target: &RequestTarget) -> Result<Value> {
        let raw = self.request_once(target)?;
        let body = parse_http_response(&raw, self.max_body_bytes)?;
        parse_json_object(&body)
    }
}

fn find_header_end(raw: &[u8]) -> Option<(usize, usize)> {
    if let Some(pos) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
        return Some((pos, pos + 4));
    }
    raw.windows(2)
        .position(|window| window == b"\n\n")
        .map(|pos| (pos, pos + 2))
}

fn content_length_from_head(head: &[u8]) -> Result<Option<usize>> {
    let text = std::str::from_utf8(head).map_err(|_| err("HTTP headers are not UTF-8"))?;
    let mut content_length = None;
    for line in text.lines().skip(1) {
        let line = line.trim_end_matches('\r');
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("content-length") {
            let parsed = value
                .trim()
                .parse::<usize>()
                .map_err(|_| err("invalid Content-Length header"))?;
            if content_length.is_some_and(|previous| previous != parsed) {
                return Err(err("conflicting Content-Length headers"));
            }
            content_length = Some(parsed);
        }
    }
    Ok(content_length)
}

/// Validate and decode one bounded HTTP response. No redirect is followed.
pub fn parse_http_response(raw: &[u8], max_body_bytes: usize) -> Result<Vec<u8>> {
    let Some((header_end, body_start)) = find_header_end(raw) else {
        return Err(err("malformed HTTP response: missing header terminator"));
    };
    let head = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| err("malformed HTTP response: headers are not UTF-8"))?;
    let mut lines = head.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| err("malformed HTTP response: no status"))?;
    let status_line = status_line.trim_end_matches('\r');
    let mut parts = status_line.split_whitespace();
    let version = parts
        .next()
        .ok_or_else(|| err("malformed HTTP response: no version"))?;
    if !version.starts_with("HTTP/1.") {
        return Err(err("unsupported HTTP response version"));
    }
    let status = parts
        .next()
        .ok_or_else(|| err("malformed HTTP response: no status code"))?
        .parse::<u16>()
        .map_err(|_| err("malformed HTTP response status code"))?;
    if (300..400).contains(&status) {
        return Err(err(format!("HTTP redirect rejected ({status})")));
    }
    if status != 200 {
        return Err(err(format!("HTTP error status rejected ({status})")));
    }

    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| err("malformed HTTP response header"))?;
        let key = name.trim().to_ascii_lowercase();
        let value = value.trim().to_owned();
        if key == "content-length" && headers.get(&key).is_some_and(|old| old != &value) {
            return Err(err("conflicting Content-Length headers"));
        }
        headers.insert(key, value);
    }

    let raw_body = &raw[body_start..];
    let body = if let Some(encoding) = headers.get("transfer-encoding") {
        if !encoding.eq_ignore_ascii_case("chunked") {
            return Err(err("unsupported Transfer-Encoding"));
        }
        decode_chunked(raw_body, max_body_bytes)?
    } else if let Some(length) = headers.get("content-length") {
        let length = length
            .parse::<usize>()
            .map_err(|_| err("invalid Content-Length header"))?;
        if length > max_body_bytes {
            return Err(err("HTTP response body exceeds size limit"));
        }
        if raw_body.len() < length {
            return Err(err("truncated HTTP response body"));
        }
        raw_body[..length].to_vec()
    } else {
        if raw_body.len() > max_body_bytes {
            return Err(err("HTTP response body exceeds size limit"));
        }
        raw_body.to_vec()
    };
    if body.len() > max_body_bytes {
        return Err(err("HTTP response body exceeds size limit"));
    }
    Ok(body)
}

fn decode_chunked(raw: &[u8], max_body_bytes: usize) -> Result<Vec<u8>> {
    let mut decoded = Vec::new();
    let mut index = 0usize;
    loop {
        let line_end = raw[index..]
            .windows(2)
            .position(|window| window == b"\r\n")
            .map(|pos| index + pos)
            .ok_or_else(|| err("malformed chunked response"))?;
        let size_line =
            std::str::from_utf8(&raw[index..line_end]).map_err(|_| err("malformed chunk size"))?;
        let size_part = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_part, 16).map_err(|_| err("invalid chunk size"))?;
        index = line_end + 2;
        if size == 0 {
            break;
        }
        if decoded
            .len()
            .checked_add(size)
            .is_none_or(|total| total > max_body_bytes)
        {
            return Err(err("chunked body exceeds size limit"));
        }
        let end = index
            .checked_add(size)
            .ok_or_else(|| err("chunk size overflow"))?;
        if end + 2 > raw.len() || &raw[end..end + 2] != b"\r\n" {
            return Err(err("truncated chunked response"));
        }
        decoded.extend_from_slice(&raw[index..end]);
        index = end + 2;
    }
    Ok(decoded)
}

pub fn parse_json_object(body: &[u8]) -> Result<Value> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|e| err(format!("invalid JSON response body: {e}")))?;
    if !value.is_object() {
        return Err(err("response body must be a JSON object"));
    }
    Ok(value)
}

pub struct OfflineFetcher {
    bodies: VecDeque<Value>,
}

impl OfflineFetcher {
    pub fn load(path: &Path, max_body_bytes: usize) -> Result<Self> {
        let bytes =
            fs::read(path).map_err(|e| err(format!("failed to read offline replay: {e}")))?;
        if bytes.len() > MAX_OFFLINE_FILE_BYTES {
            return Err(err("offline replay file exceeds size limit"));
        }
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|e| err(format!("invalid offline replay JSON: {e}")))?;
        let array = value
            .as_array()
            .ok_or_else(|| err("offline replay must be a JSON array"))?;
        if array.len() != 4 {
            return Err(err(
                "offline replay must contain exactly four response bodies",
            ));
        }
        let mut bodies = VecDeque::with_capacity(4);
        for body in array {
            if !body.is_object() {
                return Err(err("offline replay bodies must be JSON objects"));
            }
            let encoded_len = serde_json::to_vec(body)
                .map_err(|e| err(format!("failed to size offline body: {e}")))?
                .len();
            if encoded_len > max_body_bytes {
                return Err(err("offline replay body exceeds size limit"));
            }
            bodies.push_back(body.clone());
        }
        Ok(Self { bodies })
    }
}

impl Fetcher for OfflineFetcher {
    fn fetch(&mut self, _target: &RequestTarget) -> Result<Value> {
        self.bodies
            .pop_front()
            .ok_or_else(|| err("offline replay exhausted before workflow completed"))
    }
}
