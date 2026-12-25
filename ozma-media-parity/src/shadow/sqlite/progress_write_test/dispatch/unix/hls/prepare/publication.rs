// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Only the singleton publication reservation can authorize orphan cleanup.
use super::*;
pub(super) mod initial;
use std::{ffi::CString, io::ErrorKind, os::unix::net::UnixStream};

pub(super) const RENAMED: &str = "private/renamed.sock";
pub(super) const COMMITTED: &str = "private/committed.sock";

// Synchronous, bounded, test-only barrier: never suspend a rusqlite
// transaction across an await, and never take a fault selector from HTTP.
pub(super) fn checkpoint(root: &Path, name: &str, id: &str) -> Result<(), u16> {
    let path = root.join(name);
    if path.exists() {
        let mut socket = UnixStream::connect(path).map_err(|_| 503u16)?;
        socket.set_read_timeout(Some(LIMIT)).map_err(|_| 503u16)?;
        socket.write_all(id.as_bytes()).map_err(|_| 503u16)?;
        socket
            .write_all(&std::process::id().to_be_bytes())
            .map_err(|_| 503u16)?;
        let mut byte = [0];
        socket.read_exact(&mut byte).map_err(|_| 503u16)?;
        if byte != [1] {
            return Err(503);
        }
    }
    Ok(())
}

pub(super) fn rename(stage: &Path, dest: &Path) -> Result<(), u16> {
    let name = |p: &Path| CString::new(p.as_os_str().as_encoded_bytes()).map_err(|_| 503u16);
    let (from, to) = (name(stage)?, name(dest)?);
    // SAFETY: both NUL-terminated absolute paths remain alive for the call.
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } != 0
    {
        return Err(503);
    }
    Ok(())
}

fn identity(path: &Path, dir: bool) -> Result<Value, u16> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| 503u16)?;
    let meta = file.metadata().map_err(|_| 503u16)?;
    if meta.mode() & 0o077 != 0
        || (dir && !meta.is_dir())
        || (!dir && (!meta.is_file() || meta.nlink() != 1 || meta.len() > MAX as u64))
    {
        return Err(503);
    }
    let mut stamp = json!({"dev":meta.dev(),"ino":meta.ino()});
    if !dir {
        let mut bytes = Vec::new();
        file.take(MAX as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| 503u16)?;
        if bytes.len() as u64 != meta.len() {
            return Err(503);
        }
        stamp["blocks"] = json!(bytes
            .chunks(BLOCK)
            .map(|b| format!("{:x}", Sha256::digest(b)))
            .collect::<Vec<_>>());
    }
    Ok(stamp)
}

fn unused(tx: &Transaction, id: &str, dest: &Path) -> Result<(), u16> {
    let stage = dest.with_file_name(format!(".{id}.building"));
    let occupied:bool=tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM media_hls_sessions WHERE session_id=?1 OR package_root IN (?2,?3))
          OR EXISTS(SELECT 1 FROM fixture_hls_pins WHERE session_id=?1)",
        params![id,dest.to_str(),stage.to_str()],|r|r.get(0)).map_err(|_|503u16)?;
    if occupied || !valid_id(id) || matches!(id, SESSION | ticket::SIBLING) {
        return Err(503);
    }
    Ok(())
}

pub(super) fn seal(worker: &Writer, id: &str, stage: &Path, pins: &Value) -> Result<Value, u16> {
    let mut seal = json!({"id":id,"offer":OFFER,"scope":SCOPE,"generation":worker.generation});
    seal[""] = identity(stage, true)?;
    seal["240p"] = identity(&stage.join("240p"), true)?;
    let dual = pins.get(HIGH[1]).is_some();
    seal["dual"] = json!(dual);
    if dual {
        seal["360p"] = identity(&stage.join("360p"), true)?;
    }
    for asset in assets(dual) {
        seal[asset] = identity(&stage.join(asset), false)?;
        if seal[asset]["blocks"] != pins[asset] {
            return Err(503);
        }
    }
    Ok(seal)
}

pub(super) fn begin(
    worker: &Writer,
    cx: &Cx,
    db: &mut Connection,
    id: &str,
    stage: &Path,
    dual: bool,
    compatibility: bool,
) -> Result<Value, u16> {
    let mut record = json!({"id":id,"offer":OFFER,"scope":SCOPE,"generation":worker.generation,"initializing":true,"outputs":{},"dual":dual,"compatibility":compatibility});
    for name in assets(dual).filter(|a| a.ends_with(".ts")) {
        record["outputs"][name] = json!("");
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| 503u16)?;
    let dest = worker.root.join("hls").join(id);
    unused(&tx, id, &dest)?;
    if present(stage)? || present(&dest)? {
        return Err(503);
    }
    tx.execute(
        "INSERT INTO fixture_hls_reservation VALUES(1,?,?,?)",
        params![id, worker.generation, record.to_string()],
    )
    .map_err(|_| 503u16)?;
    fence(worker, cx)?;
    tx.commit().map_err(|_| 503u16)?;
    Ok(record)
}

// Persist the bounded expected bytes before the worker's first segment
// write. Even an interrupted write must match an exact prefix on recovery.
pub(super) fn record_output(
    worker: &Writer,
    cx: &Cx,
    db: &mut Connection,
    id: &str,
    bytes: &[u8],
    name: &str,
) -> Result<(), u16> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| 503u16)?;
    if tx
        .execute(
            "UPDATE fixture_hls_reservation SET seal=json_set(seal,?,?)
        WHERE slot=1 AND session_id=? AND generation=? AND json_extract(seal,'$.encoding')=1",
            params![
                format!(r#"$.outputs."{name}""#),
                ozma_capability::wire::b64_encode(bytes),
                id,
                worker.generation
            ],
        )
        .map_err(|_| 503u16)?
        != 1
    {
        return Err(503);
    }
    fence(worker, cx)?;
    tx.commit().map_err(|_| 503u16)
}

fn encoding_record(db: &Connection, worker: &Writer, id: &str) -> Result<Value, u16> {
    let raw:String=db.query_row(
        "SELECT seal FROM fixture_hls_reservation WHERE slot=1 AND session_id=? AND generation=?",
        params![id,worker.generation],|r|r.get(0)).map_err(|_|503u16)?;
    let record: Value = serde_json::from_str(&raw).map_err(|_| 503u16)?;
    if record["encoding"] != true
        || record["id"] != id
        || record["generation"] != worker.generation
        || record["offer"] != OFFER
        || record["scope"] != SCOPE
    {
        return Err(503);
    }
    Ok(record)
}

pub(super) fn remove_caption(
    worker: &Writer,
    cx: &Cx,
    db: &Connection,
    id: &str,
    stage: &Path,
) -> Result<(), u16> {
    let record = encoding_record(db, worker, id)?;
    for name in ["", "240p", CAPTION] {
        let path = if name.is_empty() {
            stage.to_owned()
        } else {
            stage.join(name)
        };
        if identity(&path, name != CAPTION)? != record[name] {
            return Err(503);
        }
    }
    fence(worker, cx)?;
    fs::remove_file(stage.join(CAPTION)).map_err(|_| 503u16)
}

pub(super) fn reserve(
    worker: &Writer,
    cx: &Cx,
    db: &mut Connection,
    id: &str,
    stage: &Path,
    pins: &Value,
) -> Result<(), u16> {
    let seal = seal(worker, id, stage, pins)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| 503u16)?;
    unused(&tx, id, &worker.root.join("hls").join(id))?;
    let mut prior = encoding_record(&tx, worker, id)?;
    if prior["dual"] != seal["dual"] {
        return Err(503);
    }
    let dual = seal["dual"] == true;
    for name in dirs(dual).chain(assets(dual)) {
        if name.ends_with(".ts") {
            verify_output(&mut prior, stage, name, false)?;
        }
        if prior[name] != seal[name] {
            return Err(503);
        }
    }
    tx.execute(
        "UPDATE fixture_hls_reservation SET seal=? WHERE slot=1",
        [seal.to_string()],
    )
    .map_err(|_| 503u16)?;
    fence(worker, cx)?;
    tx.commit().map_err(|_| 503u16)
}

pub(super) fn release(tx: &Transaction, id: &str) -> Result<(), u16> {
    if tx
        .execute(
            "DELETE FROM fixture_hls_reservation WHERE slot=1 AND session_id=?",
            [id],
        )
        .map_err(|_| 503u16)?
        != 1
    {
        return Err(503);
    }
    Ok(())
}

// Transfer only a matching fixture session to the same durable cleanup
// record used for interrupted publication. Never delete an arbitrary path.
pub(super) fn close(worker: &Writer, cx: &Cx, id: &str) -> Result<(), u16> {
    close_owned(worker, cx, id, None)
}

pub(super) fn close_owned(
    worker: &Writer,
    cx: &Cx,
    id: &str,
    expected: Option<&Value>,
) -> Result<(), u16> {
    if !valid_id(id) || matches!(id, SESSION | ticket::SIBLING) {
        return Err(404);
    }
    fence(worker, cx)?;
    let mut db = database(&worker.root)?;
    recover(worker, cx, &mut db)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| 503u16)?;
    let dir = worker.root.join("hls").join(id);
    let row=tx.query_row("SELECT pins,total_bytes FROM fixture_hls_pins JOIN media_hls_sessions USING(session_id)
        WHERE session_id=? AND principal_scope=? AND offer_id=? AND package_root=? AND state='ready'",
        params![id,SCOPE,OFFER,dir.to_str()],|r|Ok((r.get::<_,String>(0)?,r.get::<_,u64>(1)?))).optional().map_err(|_|503u16)?;
    let Some((raw, total)) = row else {
        return if expected.is_some() { Err(503) } else { Ok(()) };
    };
    let (size, pins) = inspect_profile(&dir, expected.is_some()).ok_or(503u16)?;
    if size != total || pins != serde_json::from_str::<Value>(&raw).map_err(|_| 503u16)? {
        return Err(503);
    }
    let seal = seal(worker, id, &dir, &pins)?;
    if let Some(expected) = expected {
        if &seal != expected
            || tx
                .execute("DELETE FROM fixture_transcode_owner WHERE hls=?", [id])
                .map_err(|_| 503u16)?
                != 1
        {
            return Err(503);
        }
    } else if worker.root.join("private/connection/transcode").is_file()
        && tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM fixture_transcode_owner WHERE hls=?)",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(|_| 503u16)?
    {
        return Err(503);
    }
    tx.execute(
        "INSERT INTO fixture_hls_reservation VALUES(1,?,?,?)",
        params![id, worker.generation, seal.to_string()],
    )
    .map_err(|_| 503u16)?;
    for sql in [
        "DELETE FROM fixture_hls_pins WHERE session_id=?",
        "DELETE FROM media_hls_sessions WHERE session_id=?",
    ] {
        if tx.execute(sql, [id]).map_err(|_| 503u16)? != 1 {
            return Err(503);
        }
    }
    fence(worker, cx)?;
    tx.commit().map_err(|_| 503u16)?;
    if expected.is_some() {
        checkpoint(&worker.root, "private/jf-retired.sock", id)?;
    }
    recover(worker, cx, &mut db)
}

fn present(path: &Path) -> Result<bool, u16> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err(503),
    }
}

fn verify_output(
    record: &mut Value,
    dir: &Path,
    name: &str,
    allow_partial: bool,
) -> Result<(), u16> {
    let path = dir.join(name);
    let expected =
        ozma_capability::wire::b64_decode(record["outputs"][name].as_str().ok_or(503u16)?)
            .map_err(|_| 503u16)?;
    let size = path.symlink_metadata().map_err(|_| 503u16)?.len() as usize;
    if expected.len() > MAX || (!allow_partial && size != expected.len()) {
        return Err(503);
    }
    let prefix = expected.get(..size).ok_or(503u16)?;
    record[name]["blocks"] = json!(prefix
        .chunks(BLOCK)
        .map(|b| format!("{:x}", Sha256::digest(b)))
        .collect::<Vec<_>>());
    Ok(())
}

pub(super) fn recover(worker: &Writer, cx: &Cx, db: &mut Connection) -> Result<(), u16> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| 503u16)?;
    let row = tx
        .query_row(
            "SELECT session_id,generation,seal FROM fixture_hls_reservation WHERE slot=1",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .map_err(|_| 503u16)?;
    let Some((id, generation, raw)) = row else {
        return Ok(());
    };
    let mut seal: Value = serde_json::from_str(&raw).map_err(|_| 503u16)?;
    if generation == 0
        || generation > worker.generation
        || seal["id"] != id
        || seal["generation"] != generation
        || seal["offer"] != OFFER
        || seal["scope"] != SCOPE
    {
        return Err(503);
    }
    let base = worker.root.join("hls");
    let dest = base.join(&id);
    let stage = base.join(format!(".{id}.building"));
    unused(&tx, &id, &dest)?;
    fence(worker, cx)?;
    let encoding = seal["encoding"] == true;
    let initializing = seal["initializing"] == true;
    if (encoding || initializing) && present(&dest)? {
        return Err(503);
    }
    let dir = match (present(&dest)?, present(&stage)?) {
        (true, true) => return Err(503),
        (true, false) => Some(dest),
        (false, true) => Some(stage),
        (false, false) => None,
    };
    if let Some(dir) = dir {
        // Validate the entire remaining set before unlinking anything. A
        // second interruption may have removed a subset of known files.
        let mut entries = Vec::new();
        let caption = (encoding || initializing) && seal.get(CAPTION).is_some();
        let dual = seal["dual"].as_bool().ok_or(503u16)?;
        for name in dirs(dual)
            .chain(assets(dual))
            .chain(caption.then_some(CAPTION))
        {
            let path = if name.is_empty() {
                dir.clone()
            } else {
                dir.join(name)
            };
            if !present(&path)? {
                continue;
            }
            let directory = matches!(name, "" | "240p" | "360p");
            if encoding && name.ends_with(".ts") {
                verify_output(&mut seal, &dir, name, true)?;
            }
            if identity(&path, directory)? != seal[name] {
                return Err(503);
            }
            if directory {
                for entry in fs::read_dir(&path).map_err(|_| 503u16)? {
                    let child = entry.map_err(|_| 503u16)?.path();
                    if child != dir.join("240p")
                        && !(dual && child == dir.join("360p"))
                        && !(caption && child == dir.join(CAPTION))
                        && !assets(dual).any(|a| child == dir.join(a))
                    {
                        return Err(503);
                    }
                }
            }
            entries.push((name, path, directory));
        }
        for (name, path, directory) in entries.into_iter().rev() {
            fence(worker, cx)?;
            if identity(&path, directory)? != seal[name] {
                return Err(503);
            }
            if directory {
                fs::remove_dir(path)
            } else {
                fs::remove_file(path)
            }
            .map_err(|_| 503u16)?;
            if !directory && worker.root.join("private/jf-unlink.sock").exists() {
                checkpoint(&worker.root, "private/jf-unlink.sock", &id)?;
            }
        }
    }
    fence(worker, cx)?;
    release(&tx, &id)?;
    tx.commit().map_err(|_| 503u16)
}
