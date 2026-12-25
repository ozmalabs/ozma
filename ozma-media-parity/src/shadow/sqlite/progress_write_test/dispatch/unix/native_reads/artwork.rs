// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use axum::body::Bytes;
use ozma_capability::capability::ResponseBody;
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    },
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::{mpsc, watch},
};

mod tests;
const BLOCK: usize = 16384;
const GATE: &str = "private/art-block.sock";
const COUNT: &str = "private/art-blocks";
pub(in super::super) enum Access {
    Native,
    Jellyfin {
        viewer: String,
        item: String,
        login: String,
    },
}

pub(super) fn get(tx: &Transaction, worker: &Writer, cx: &Cx, path: &str) -> Result<HttpResponse> {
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
    read(tx, worker, cx, (entity, id, kind, index), Access::Native)
}

type Key<'a> = (&'a str, &'a str, &'a str, i64);
#[derive(PartialEq)]
struct Record {
    name: String,
    mime: String,
    size: u64,
    digest: String,
}
fn lookup(tx: &Transaction, (entity, id, kind, index): Key<'_>) -> Result<Option<Record>> {
    let sql = "SELECT relative_path,content_type,size_bytes,sha256 FROM media_migration_artwork
        WHERE principal_scope=? AND provider='jellyfin' AND entity_type=? AND entity_id=?
        AND image_type=? AND image_index=? AND state='current'";
    tx.query_row(sql, params![OWNER, entity, id, kind, index], |r| {
        Ok(Record {
            name: r.get(0)?,
            mime: r.get(1)?,
            size: r.get(2)?,
            digest: r.get(3)?,
        })
    })
    .optional()
}

pub(in super::super) fn read(
    tx: &Transaction,
    worker: &Writer,
    cx: &Cx,
    key: Key<'_>,
    access: Access,
) -> Result<HttpResponse> {
    let root = &worker.root;
    let Some(record) = lookup(tx, key)? else {
        return Ok(detail(404, "Artwork is unavailable"));
    };
    if !root.join("private/art-configured").is_file() {
        return Ok(detail(503, "Media artwork storage is not configured"));
    }
    let Record {
        name,
        mime,
        size,
        digest,
    } = &record;
    if matches!(access, Access::Native)
        && fs::read_to_string(root.join("private/art-configured"))
            .as_deref()
            .ok()
            != Some(USER)
    {
        return Ok(detail(
            403,
            "Catalog is not bound to this authenticated user",
        ));
    }
    if matches!(access, Access::Jellyfin { .. })
        && (name.starts_with('/') || name.contains('\\') || name.split('/').any(|p| p == ".."))
    {
        return Ok(detail(503, "Stored artwork reference is invalid"));
    }
    if !matches!(
        mime.as_str(),
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    ) || !(1..=8388608).contains(size)
    {
        return Err(InvalidQuery);
    }
    let mut file = open(root, name, *size)?;
    let stamp = identity(&file)?;
    // Keep Python's pre-header digest failure, without retaining the image.
    let mut hash = Sha256::new();
    let mut pins = Vec::new();
    let mut buf = vec![0; BLOCK];
    let mut remaining = *size as usize;
    while remaining != 0 {
        let n = remaining.min(BLOCK);
        file.read_exact(&mut buf[..n]).map_err(|_| InvalidQuery)?;
        hash.update(&buf[..n]);
        pins.push(Sha256::digest(&buf[..n]).into());
        remaining -= n;
    }
    if format!("{:x}", hash.finalize()) != *digest {
        return Err(InvalidQuery);
    }
    let mut reply = HttpResponse::new(200, Bytes::new())
        .header("content-length", &size.to_string())
        .header("content-type", mime)
        .header("cache-control", "private, max-age=3600")
        .header("etag", &format!("\"{digest}\""));
    let mut transfer = Transfer {
        file,
        stamp,
        record,
        access,
        worker: worker.clone(),
        cx: cx.clone(),
        entity: key.0.into(),
        id: key.1.into(),
        kind: key.2.into(),
        index: key.3,
        pins,
        offset: 0,
    };
    let first = transfer.next()?.ok_or(InvalidQuery)?;
    if transfer.offset == transfer.record.size {
        reply.body = ResponseBody::Full(first);
        return Ok(reply);
    }
    let (sender, receiver) = mpsc::channel(1);
    sender.try_send(first).map_err(|_| InvalidQuery)?;
    if !worker
        .streams
        .spawn(move |stop| transfer.pump(sender, stop))
    {
        return Err(InvalidQuery);
    }
    reply.body = ResponseBody::Stream(receiver);
    Ok(reply)
}

fn open(root: &Path, name: &str, size: u64) -> Result<fs::File> {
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
    Ok(file)
}
type Stamp = (u64, u64, i64, i64);
fn identity(file: &fs::File) -> Result<Stamp> {
    let m = file.metadata().map_err(|_| InvalidQuery)?;
    Ok((m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
}
struct Transfer {
    worker: Writer,
    cx: Cx,
    access: Access,
    entity: String,
    id: String,
    kind: String,
    index: i64,
    record: Record,
    file: fs::File,
    stamp: Stamp,
    pins: Vec<[u8; 32]>,
    offset: u64,
}
impl Transfer {
    fn check(&self) -> Result<()> {
        let root = &self.worker.root;
        watches::fence(&self.worker, &self.cx)?;
        if !root.join("private/art-configured").is_file()
            || identity(&self.file)? != self.stamp
            || identity(&open(root, &self.record.name, self.record.size)?)? != self.stamp
        {
            return Err(InvalidQuery);
        }
        if let Access::Jellyfin {
            viewer,
            item,
            login,
        } = &self.access
        {
            if direct::connection::viewer(&self.worker, viewer).is_none()
                || fs::read_to_string(root.join("private/connection/library-scope"))
                    .as_deref()
                    .ok()
                    != Some(OWNER)
                || root.join("compat/catalog.sqlite").canonicalize().ok()
                    != Some(root.join("index/native.sqlite"))
            {
                return Err(InvalidQuery);
            }
            let db = stores::read(&root.join("compat/compat.sqlite"))?;
            db.query_row("SELECT 1 FROM compat_tokens t JOIN compat_item_ids i ON i.user_id=t.user_id
                WHERE t.token_hash=? AND t.user_id=? AND t.revoked_at IS NULL AND t.expires_at>?
                AND i.compat_id=? AND i.principal_scope=? AND i.provider='jellyfin' AND i.provider_item_id=?",
                params![login,viewer,hls::prepare::transcode::now(root)?,item,OWNER,self.id],|_|Ok(()))?;
        } else if fs::read_to_string(root.join("private/art-configured"))
            .as_deref()
            .ok()
            != Some(USER)
        {
            return Err(InvalidQuery);
        }
        let key = (&*self.entity, &*self.id, &*self.kind, self.index);
        if self
            .worker
            .progress
            .get()
            .ok_or(InvalidQuery)?
            .read_progress(|tx| lookup(tx, key))?
            .as_ref()
            != Some(&self.record)
        {
            return Err(InvalidQuery);
        }
        Ok(())
    }
    fn next(&mut self) -> Result<Option<Bytes>> {
        if self.offset == self.record.size {
            return Ok(None);
        }
        self.check()?;
        let mut block = vec![0; BLOCK.min((self.record.size - self.offset) as usize)];
        self.file
            .read_exact_at(&mut block, self.offset)
            .map_err(|_| InvalidQuery)?;
        if self.pins[self.offset as usize / BLOCK] != <[u8; 32]>::from(Sha256::digest(&block)) {
            return Err(InvalidQuery);
        }
        self.check()?;
        self.offset += block.len() as u64;
        if let Ok(mut trace) = fs::OpenOptions::new()
            .append(true)
            .open(self.worker.root.join(COUNT))
        {
            trace.write_all(b".").map_err(|_| InvalidQuery)?;
        }
        Ok(Some(block.into()))
    }
    async fn pump(mut self, tx: mpsc::Sender<Bytes>, mut stop: watch::Receiver<bool>) {
        let path = self.worker.root.join(GATE);
        let mut gate = if path.exists() {
            Some(UnixStream::connect(path).await.unwrap())
        } else {
            None
        };
        let result = tokio::select! {biased;
            _=stop.changed()=>b's',
            _=tx.closed()=>b'c',
            out=async{
                if let Some(gate)=&mut gate{if !matches!(timeout(LIMIT,gate.read_u8()).await,Ok(Ok(1))){return b'r';}}
                hls::pump_blocks(&tx,||self.next().map_err(|_|"artwork unavailable")).await
            }=>out,
        };
        drop(tx);
        drop(self);
        if let Some(mut socket) = gate {
            let _ = socket.write_u8(result).await;
        }
    }
}
