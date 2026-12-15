// SPDX-License-Identifier: AGPL-3.0-only
//! Starlette `request.form()` for the login and token routes.
//!
//! * `application/x-www-form-urlencoded`: python-multipart's querystring
//!   parser splits on `&` and `;`, `+` is a space, percent escapes are
//!   UTF-8 (`unquote_plus`, invalid sequences replaced).
//! * `multipart/form-data`: text fields; a part with a `filename` is an
//!   upload (`UploadFile`), which the legacy handlers would stringify, and is
//!   dropped here (README, difference D-FORM-FILE).
//! * any other content type: an empty form.
//!
//! `FormData.get` returns the last value of a repeated field.

use crate::pyhttp;

/// Field name and value pairs, in order.
#[derive(Debug, Default, Clone)]
pub struct Form(pub Vec<(String, String)>);

impl Form {
    /// The last value of `key` (`ImmutableMultiDict.get`).
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    pub fn parse(content_type: Option<&str>, body: &[u8]) -> Form {
        let ct = content_type.unwrap_or("");
        let main = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        match main.as_str() {
            "application/x-www-form-urlencoded" => Form(urlencoded(body)),
            "multipart/form-data" => match param(ct, "boundary") {
                Some(b) => Form(multipart(body, &b)),
                None => Form::default(),
            },
            _ => Form::default(),
        }
    }
}

fn unquote_plus(raw: &[u8]) -> String {
    // Starlette decodes the raw bytes as latin-1, then unquote_plus.
    let s: String = raw.iter().map(|&b| if b == b'+' { ' ' } else { b as char }).collect();
    pyhttp::unquote(&s)
}

pub fn urlencoded(body: &[u8]) -> Vec<(String, String)> {
    body.split(|&b| b == b'&' || b == b';')
        .filter(|p| !p.is_empty())
        .filter_map(|p| {
            let i = p.iter().position(|&b| b == b'=')?;
            Some((unquote_plus(&p[..i]), unquote_plus(&p[i + 1..])))
        })
        .collect()
}

/// A content-type parameter (`boundary`), quotes removed.
fn param(ct: &str, name: &str) -> Option<String> {
    ct.split(';').skip(1).find_map(|p| {
        let (k, v) = p.trim().split_once('=')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim().trim_matches('"').to_string())
    })
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > hay.len() {
        return None;
    }
    hay[from..].windows(needle.len()).position(|w| w == needle).map(|i| i + from)
}

pub fn multipart(body: &[u8], boundary: &str) -> Vec<(String, String)> {
    let delim = format!("--{boundary}").into_bytes();
    let mut out = Vec::new();
    let Some(mut pos) = find(body, &delim, 0) else { return out };
    loop {
        pos += delim.len();
        if body[pos..].starts_with(b"--") {
            break;
        }
        if body[pos..].starts_with(b"\r\n") {
            pos += 2;
        }
        let Some(hend) = find(body, b"\r\n\r\n", pos) else { break };
        let headers = String::from_utf8_lossy(&body[pos..hend]).into_owned();
        let start = hend + 4;
        let Some(next) = find(body, &delim, start) else { break };
        let end = if next >= 2 && &body[next - 2..next] == b"\r\n" { next - 2 } else { next };
        let mut name = None;
        let mut file = false;
        for line in headers.split("\r\n") {
            let Some((k, v)) = line.split_once(':') else { continue };
            if k.trim().eq_ignore_ascii_case("content-disposition") {
                name = param(&format!("x;{v}"), "name");
                file = param(&format!("x;{v}"), "filename").is_some();
            }
        }
        if let (Some(n), false) = (name, file) {
            out.push((n, String::from_utf8_lossy(&body[start..end]).into_owned()));
        }
        pos = next;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urlencoded_like_python_multipart() {
        let f = Form::parse(Some("application/x-www-form-urlencoded"), b"username=bob;password=a+b%2B1&x=%E2%82%AC&y=&z");
        assert_eq!(f.get("username"), Some("bob"));
        assert_eq!(f.get("password"), Some("a b+1"));
        assert_eq!(f.get("x"), Some("\u{20ac}"));
        assert_eq!(f.get("y"), Some(""));
        assert_eq!(f.get("z"), None);
        let f = Form::parse(Some("application/x-www-form-urlencoded"), b"a=1&a=2");
        assert_eq!(f.get("a"), Some("2"));
        assert!(Form::parse(Some("application/json"), b"{\"a\":1}").0.is_empty());
    }

    #[test]
    fn multipart_text_fields() {
        let body = b"--B\r\nContent-Disposition: form-data; name=\"username\"\r\n\r\ngus\r\n--B\r\nContent-Disposition: form-data; name=\"f\"; filename=\"x\"\r\n\r\nzz\r\n--B\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\ngus-pw\r\n--B--\r\n";
        let f = Form::parse(Some("multipart/form-data; boundary=B"), body);
        assert_eq!(f.0, vec![("username".to_string(), "gus".to_string()), ("password".to_string(), "gus-pw".to_string())]);
    }
}
