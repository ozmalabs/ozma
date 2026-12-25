// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
};

pub(super) fn get(tx: &Transaction, root: &Path, path: &str) -> Result<HttpResponse> {
    let parts = path
        .strip_prefix("/api/v1/media/catalog/artwork/")
        .ok_or(InvalidQuery)?
        .split('/')
        .map(|s| crate::shadow::percent_decode_query_component(&s.replace('+', "%2B")))
        .collect::<Vec<_>>();
    let [entity, id, kind, raw] = parts.as_slice() else {
        return Err(InvalidQuery);
    };
    let Ok(index) = raw.parse::<i64>() else {
        return Ok(HttpResponse::json(
            422,
            &json!({"detail":[{"type":"int_parsing","loc":["path","image_index"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":raw}]}),
        ));
    };
    if !matches!(entity.as_str(), "item" | "collection")
        || id.trim().is_empty()
        || !matches!(
            kind.as_str(),
            "Primary" | "Thumb" | "Logo" | "Art" | "Banner" | "Disc" | "Box" | "Backdrop"
        )
        || !(0..=3).contains(&index)
    {
        return Ok(detail(422, "Migration artwork identity is invalid."));
    }
    read(tx, root, entity, id, kind, index, false)
}

pub(in super::super) fn read(
    tx: &Transaction,
    root: &Path,
    entity: &str,
    id: &str,
    kind: &str,
    index: i64,
    compat: bool,
) -> Result<HttpResponse> {
    let sql = "SELECT relative_path,content_type,size_bytes,sha256 FROM media_migration_artwork
        WHERE principal_scope=? AND provider='jellyfin' AND entity_type=? AND entity_id=?
        AND image_type=? AND image_index=? AND state='current'";
    let row = tx
        .query_row(sql, params![OWNER, entity, id, kind, index], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, u64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .optional()?;
    let Some((name, mime, size, digest)) = row else {
        return Ok(detail(404, "Artwork is unavailable"));
    };
    if !root.join("private/art-configured").is_file() {
        return Ok(detail(503, "Media artwork storage is not configured"));
    }
    if compat
        && (name.starts_with('/') || name.contains('\\') || name.split('/').any(|p| p == ".."))
    {
        return Ok(detail(503, "Stored artwork reference is invalid"));
    }
    if !matches!(
        mime.as_str(),
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    ) || !(1..=8388608).contains(&size)
    {
        return Err(InvalidQuery);
    }
    let mut file = fs::File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root.join(ART_ROOT))
        .map_err(|_| InvalidQuery)?;
    if file.metadata().map_err(|_| InvalidQuery)?.mode() & 0o077 != 0 {
        return Err(InvalidQuery);
    }
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        if matches!(part, "" | "." | "..") {
            return Err(InvalidQuery);
        }
        let mut flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
        if parts.peek().is_some() {
            flags |= libc::O_DIRECTORY;
        }
        file = fs::File::options()
            .read(true)
            .custom_flags(flags)
            .open(format!("/proc/self/fd/{}/{part}", file.as_raw_fd()))
            .map_err(|_| InvalidQuery)?;
    }
    let info = file.metadata().map_err(|_| InvalidQuery)?;
    if !info.is_file() || info.nlink() != 1 || info.len() != size {
        return Err(InvalidQuery);
    }
    let mut bytes = Vec::new();
    file.take(size + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| InvalidQuery)?;
    if bytes.len() as u64 != size || format!("{:x}", Sha256::digest(&bytes)) != digest {
        return Err(InvalidQuery);
    }
    let mut reply = HttpResponse::new(200, bytes);
    if compat {
        reply = reply.header("content-length", &size.to_string());
    }
    Ok(reply
        .header("content-type", &mime)
        .header("cache-control", "private, max-age=3600")
        .header("etag", &format!("\"{digest}\"")))
}
