//! Direct-stream reads and isolated compatibility fixture mutations.

pub mod mutations;

use crate::shadow::{sqlite::handoff_binding_active, ShadowViewerBinding};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy)]
pub struct Catalog<'a> {
    pub viewer: &'a str,
    pub scope: &'a str,
    pub users: &'a [String],
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Unauthorized,
    Forbidden,
    Unavailable,
    Login,
    Ticket { offer: String, grant: String },
}

fn digest(value: &str) -> Option<String> {
    (!value.is_empty() && value.chars().count() <= 256)
        .then(|| format!("{:x}", Sha256::digest(value.as_bytes())))
}

fn login(headers: &[(String, String)]) -> Option<&str> {
    let first = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    if let Some(token) = first("x-emby-token")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(token);
    }
    let (scheme, fields) = first("authorization")?.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("MediaBrowser") {
        return None;
    }
    fields.split(',').find_map(|field| {
        let (key, value) = field.trim_start().split_once("=\"")?;
        let (token, _) = value.split_once('"')?;
        (key.eq_ignore_ascii_case("Token") && !token.contains('\\')).then_some(token)
    })
}

/// Inputs are the decoded path, last api_key and ordered request headers.
/// Database errors must never be treated as a reason to try another credential.
pub fn authorize(
    db: &Path,
    catalog: &Catalog<'_>,
    path: &str,
    ticket: Option<&str>,
    headers: &[(String, String)],
    now: i64,
) -> rusqlite::Result<Decision> {
    let Some(item) = path
        .strip_prefix("/emby")
        .unwrap_or(path)
        .strip_prefix("/Videos/")
        .and_then(|p| p.strip_suffix("/stream"))
        .filter(|s| s.len() == 36 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
    else {
        return Ok(Decision::Unavailable);
    };
    let mut conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tx = conn.transaction()?;
    let binding = if let Some(hash) = ticket.and_then(digest) {
        tx.query_row(
            "SELECT t.user_id,t.offer_id,t.grant_id FROM compat_stream_tickets t
             JOIN compat_tokens a ON a.token_hash=t.token_hash AND a.user_id=t.user_id
             WHERE t.ticket_hash=?1 AND t.item_id=?2 AND t.expires_at>?3 AND a.expires_at>?3
             AND t.revoked_at IS NULL AND a.revoked_at IS NULL",
            params![hash, item, now],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    Decision::Ticket {
                        offer: r.get(1)?,
                        grant: r.get(2)?,
                    },
                ))
            },
        )
        .optional()?
        .filter(|(user, _)| catalog.users.contains(user))
    } else {
        None
    };
    let (user, decision) = if let Some(binding) = binding {
        binding
    } else {
        let Some(hash) = login(headers).and_then(digest) else {
            return Ok(Decision::Unauthorized);
        };
        let Some(user) = tx.query_row(
            "SELECT user_id FROM compat_tokens WHERE token_hash=? AND expires_at>? AND revoked_at IS NULL",
            params![hash, now], |r| r.get::<_, String>(0),
        ).optional()?.filter(|user| catalog.users.contains(user)) else { return Ok(Decision::Unauthorized) };
        (user, Decision::Login)
    };
    if user != catalog.viewer {
        return Ok(Decision::Forbidden);
    }
    let mapped: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM compat_item_ids WHERE compat_id=? AND user_id=? AND principal_scope=?
         AND provider='jellyfin' AND provider_item_id='movie')",
        params![item, user, catalog.scope], |r| r.get(0),
    )?;
    Ok(if mapped {
        decision
    } else {
        Decision::Unavailable
    })
}

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl Response {
    fn new(status: u16, body: Vec<u8>, mime: &str) -> Self {
        let mut headers = BTreeMap::from([
            ("content-length".into(), body.len().to_string()),
            ("content-type".into(), mime.into()),
        ]);
        if status != 401 {
            headers.insert("vary".into(), "Origin".into());
        }
        Self {
            status,
            headers,
            body,
        }
    }
    fn error(status: u16, message: &str) -> Self {
        let key = if status == 401 { "error" } else { "detail" };
        Self::new(
            status,
            serde_json::json!({(key):message}).to_string().into_bytes(),
            "application/json",
        )
    }
}

fn byte_range(value: &str, size: usize) -> Option<std::ops::Range<usize>> {
    let (unit, spec) = value.trim().split_once('=')?;
    let (start, end) = spec.split_once('-')?;
    let number = |s: &str| {
        (s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit())).then_some(())?;
        Some(s.parse::<u128>().ok()?.min(size as u128) as usize)
    };
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    if start.is_empty() {
        let n = number(end)?;
        return (n > 0).then_some(size - n..size);
    }
    let start = number(start)?;
    let end = if end.is_empty() {
        size
    } else {
        (number(end)? + 1).min(size)
    };
    (start < end).then_some(start..end)
}

/// Only the launcher supplies the private fixture directory. No request or
/// database field is interpreted as a filesystem name.
#[derive(Clone)]
pub struct DirectStream {
    root: PathBuf,
    identity: (u64, u64),
}

pub const BLOCK: usize = 64 * 1024;

#[derive(PartialEq, Eq)]
struct Binding {
    decision: Decision,
    offer: String,
    grant: String,
    payload: String,
    content: String,
    destination: String,
}

pub struct Transfer<'a> {
    source: &'a DirectStream,
    catalog: Catalog<'a>,
    path: &'a str,
    ticket: Option<&'a str>,
    headers: &'a [(String, String)],
    binding: Binding,
    file: fs::File,
    stamp: fs::Metadata,
    range: std::ops::Range<usize>,
}

impl Transfer<'_> {
    /// A failed recheck terminates this transfer, even if access later returns.
    pub fn next_block(&mut self) -> io::Result<Option<Vec<u8>>> {
        if self.range.is_empty() {
            return Ok(None);
        }
        let start = self.range.start;
        let end = (start + BLOCK).min(self.range.end);
        self.range.start = self.range.end;
        let current = self
            .source
            .binding(&self.catalog, self.path, self.ticket, self.headers)
            .map_err(io::Error::other)?;
        if current.ok().as_ref() != Some(&self.binding)
            || !self.source.stable(&self.file, &self.stamp)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut bytes = vec![0; end - start];
        self.file.read_exact_at(&mut bytes, start as u64)?;
        if !self.source.stable(&self.file, &self.stamp) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.range.start = end;
        Ok(Some(bytes))
    }
}

impl DirectStream {
    pub fn open(root: &Path) -> std::io::Result<Self> {
        let root = root.canonicalize()?;
        let meta = root.metadata()?;
        if !meta.is_dir() || meta.mode() & 0o077 != 0 {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        let mut stream = Self {
            root,
            identity: (0, 0),
        };
        stream.identity = stream
            .source_identity()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        Ok(stream)
    }

    fn source_identity(&self) -> Option<(u64, u64)> {
        let dir = self.root.join("source").symlink_metadata().ok()?;
        let file = self
            .root
            .join("source/sample.mp4")
            .symlink_metadata()
            .ok()?;
        (dir.is_dir()
            && dir.mode() & 0o077 == 0
            && file.is_file()
            && file.nlink() == 1
            && (1..=16 * 1024 * 1024).contains(&file.len()))
        .then_some((file.dev(), file.ino()))
    }

    fn stable(&self, file: &fs::File, stamp: &fs::Metadata) -> bool {
        self.source_identity() == Some(self.identity)
            && file.metadata().is_ok_and(|m| {
                (m.dev(), m.ino()) == self.identity
                    && m.len() == stamp.len()
                    && m.mtime() == stamp.mtime()
                    && m.mtime_nsec() == stamp.mtime_nsec()
                    && m.ctime() == stamp.ctime()
                    && m.ctime_nsec() == stamp.ctime_nsec()
            })
    }

    fn verified(&self, content: &str, destination: &str) -> Option<(fs::File, fs::Metadata)> {
        let path = self.root.join("source/sample.mp4");
        if self.source_identity()? != self.identity
            || format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes())) != destination
        {
            return None;
        }
        let file = fs::File::open(path).ok()?;
        let meta = file.metadata().ok()?;
        if (meta.dev(), meta.ino()) != self.identity {
            return None;
        }
        let mut hash = Sha256::new();
        let mut reader = (&file).take(meta.len());
        let mut block = vec![0; BLOCK];
        while reader.limit() > 0 {
            let n = reader.read(&mut block).ok()?;
            if n == 0 {
                return None;
            }
            hash.update(&block[..n]);
        }
        (format!("{:x}", hash.finalize()) == content && self.stable(&file, &meta))
            .then_some((file, meta))
    }

    pub fn get(
        &self,
        catalog: &Catalog<'_>,
        path: &str,
        ticket: Option<&str>,
        headers: &[(String, String)],
    ) -> rusqlite::Result<Response> {
        let (mut response, mut transfer) = self.begin(catalog, path, ticket, headers)?;
        if let Some(transfer) = transfer.as_mut() {
            // The buffered comparison helper is only for the original tiny sample.
            if transfer.stamp.len() != 16 {
                return Err(rusqlite::Error::InvalidQuery);
            }
            response.body = transfer
                .next_block()
                .map_err(|_| rusqlite::Error::InvalidQuery)?
                .unwrap_or_default();
        }
        Ok(response)
    }

    pub fn begin<'a>(
        &'a self,
        catalog: &Catalog<'a>,
        path: &'a str,
        ticket: Option<&'a str>,
        headers: &'a [(String, String)],
    ) -> rusqlite::Result<(Response, Option<Transfer<'a>>)> {
        let binding = match self.binding(catalog, path, ticket, headers)? {
            Ok(b) => b,
            Err(r) => return Ok((r, None)),
        };
        let Some((file, stamp)) = self.verified(&binding.content, &binding.destination) else {
            return Ok((
                Response::error(404, "Verified media source is unavailable"),
                None,
            ));
        };
        let (response, range) = deliver(
            stamp.len() as usize,
            format!("\"{}\"", binding.content),
            headers,
        );
        Ok((
            response,
            range.map(|range| Transfer {
                source: self,
                catalog: *catalog,
                path,
                ticket,
                headers,
                binding,
                file,
                stamp,
                range,
            }),
        ))
    }

    fn binding(
        &self,
        catalog: &Catalog<'_>,
        path: &str,
        ticket: Option<&str>,
        headers: &[(String, String)],
    ) -> rusqlite::Result<Result<Binding, Response>> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| rusqlite::Error::InvalidQuery)?
            .as_secs() as i64;
        let decision = authorize(
            &self.root.join("compat.sqlite"),
            catalog,
            path,
            ticket,
            headers,
            now,
        )?;
        let pinned = match &decision {
            Decision::Unauthorized => {
                return Ok(Err(Response::error(401, "Authentication required")))
            }
            Decision::Forbidden => {
                return Ok(Err(Response::error(
                    403,
                    "Media catalog is not bound to this user",
                )))
            }
            Decision::Unavailable => return Ok(Err(Response::error(404, "Item not found"))),
            Decision::Ticket { offer, grant } => Some((offer, grant)),
            Decision::Login => None,
        };
        let viewer = ShadowViewerBinding {
            principal_user_id: catalog.viewer.into(),
            principal_scope: catalog.scope.into(),
        };
        let mut db = Connection::open_with_flags(
            self.root.join("catalog.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let tx = db.transaction()?;
        // Single synthetic movie. Resolve grant candidates from the current index;
        // the shared reader validates catalog revision, evidence, and permissions.
        let mut stmt = tx.prepare(
            "SELECT o.offer_id,g.grant_id,json_extract(o.payload,'$.source_revision'),
            json_extract(o.payload,'$.verified_readiness_evidence.content_sha256'),
             json_extract(o.payload,'$.verified_readiness_evidence.destination_path_sha256'),o.payload
            FROM media_delivery_offers o JOIN media_offer_grants g USING(principal_scope,offer_id)
            WHERE o.principal_scope=? AND json_extract(o.payload,'$.provider')='jellyfin'
            AND json_extract(o.payload,'$.provider_item_id')='movie' ORDER BY g.grant_id",
        )?;
        let mut rows = stmt.query([catalog.scope])?;
        while let Some(row) = rows.next()? {
            let offer: String = row.get(0)?;
            let grant: String = row.get(1)?;
            if pinned.is_some_and(|(o, g)| *o != offer || *g != grant)
                || !handoff_binding_active(&tx, &viewer, &offer, &row.get::<_, String>(2)?, &grant)?
            {
                continue;
            }
            return Ok(Ok(Binding {
                decision,
                offer,
                grant,
                content: row.get(3)?,
                destination: row.get(4)?,
                payload: row.get(5)?,
            }));
        }
        Ok(Err(if pinned.is_some() {
            Response::error(403, "Playback offer grant is no longer active")
        } else {
            Response::error(404, "No ready direct-play offer is available")
        }))
    }
}

fn deliver(
    size: usize,
    etag: String,
    headers: &[(String, String)],
) -> (Response, Option<std::ops::Range<usize>>) {
    let header = |key: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    };
    let mut selected = Some(0..size);
    let mut response = if let Some(value) =
        header("range").filter(|s| !s.is_empty() && header("if-range").is_none_or(|v| v == etag))
    {
        if let Some(range) = byte_range(value, size) {
            let mut r = Response::new(206, vec![], "video/mp4");
            r.headers.insert(
                "content-range".into(),
                format!("bytes {}-{}/{size}", range.start, range.end - 1),
            );
            selected = Some(range);
            r
        } else {
            selected = None;
            let mut r = Response::error(416, "Requested byte range is not satisfiable");
            r.headers
                .insert("content-range".into(), format!("bytes */{size}"));
            r
        }
    } else {
        Response::new(200, vec![], "video/mp4")
    };
    response
        .headers
        .insert("accept-ranges".into(), "bytes".into());
    if let Some(range) = &selected {
        response
            .headers
            .insert("content-length".into(), range.len().to_string());
        response.headers.insert("etag".into(), etag);
        response
            .headers
            .insert("cache-control".into(), "private, no-store".into());
        response
            .headers
            .insert("x-content-type-options".into(), "nosniff".into());
    }
    (response, selected)
}
