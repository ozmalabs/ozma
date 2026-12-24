// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Grow the durable inventory without adopting anything found on disk.
use super::*;
use std::os::fd::AsRawFd;

pub(in super::super) const INTENT: &str = "private/intent.sock";
pub(in super::super) const UNSTAMPED: &str = "private/unstamped.sock";
pub(in super::super) const DIRECTORY: &str = "private/directory.sock";
pub(in super::super) const UNLINKED: &str = "private/unlinked.sock";
pub(in super::super) const PARTIAL: &str = "private/partial.sock";
pub(in super::super) const BEFORE_SPAWN: &str = "private/before-spawn.sock";

fn link(file: &File, path: &Path) -> Result<(), u16> {
    let src = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd())).unwrap();
    let dst = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|_| 503u16)?;
    // SAFETY: both strings and the unnamed inode stay live through linkat.
    // Follow only the procfs descriptor. An existing destination fails.
    if unsafe {
        libc::linkat(
            libc::AT_FDCWD,
            src.as_ptr(),
            libc::AT_FDCWD,
            dst.as_ptr(),
            libc::AT_SYMLINK_FOLLOW,
        )
    } != 0
    {
        return Err(503);
    }
    Ok(())
}

pub(in super::super) fn create(
    worker: &Writer,
    cx: &Cx,
    db: &mut Connection,
    id: &str,
    stage: &Path,
    mut record: Value,
    caption: Option<&[u8]>,
) -> Result<File, u16> {
    let mut prior = record.to_string();
    let mut persist = |next: &Value| -> Result<(), u16> {
        let raw = next.to_string();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| 503u16)?;
        let changed = tx
            .execute(
                "UPDATE fixture_hls_reservation SET seal=?
             WHERE slot=1 AND session_id=? AND generation=? AND seal=?",
                params![raw, id, worker.generation, prior],
            )
            .map_err(|_| 503u16)?;
        if changed != 1 {
            return Err(503);
        }
        fence(worker, cx)?;
        tx.commit().map_err(|_| 503u16)?;
        prior = raw;
        Ok(())
    };
    let pause = |point| checkpoint(&worker.root, point, id);
    pause(INTENT)?;
    for (name, path) in [("", stage.to_owned()), ("240p", stage.join("240p"))] {
        fence(worker, cx)?;
        if !name.is_empty() && identity(stage, true)? != record[""] {
            return Err(503);
        }
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|_| 503u16)?;
        record[name] = identity(&path, true)?;
        if name.is_empty() {
            pause(UNSTAMPED)?;
        }
        persist(&record)?;
        if name.is_empty() {
            pause(DIRECTORY)?;
        }
    }
    let mut segment = None;
    for (name, bytes) in [
        (ASSETS[0], MASTER.as_bytes()),
        (ASSETS[1], INDEX.as_bytes()),
        (ASSETS[2], &[][..]),
    ]
    .into_iter()
    .chain(caption.map(|b| (CAPTION, b)))
    {
        let path = stage.join(name);
        fence(worker, cx)?;
        if identity(stage, true)? != record[""]
            || identity(&stage.join("240p"), true)? != record["240p"]
        {
            return Err(503);
        }
        let mut file = File::options()
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_TMPFILE | libc::O_NOFOLLOW)
            .open(path.parent().unwrap())
            .map_err(|_| 503u16)?;
        file.write_all(bytes).map_err(|_| 503u16)?;
        let meta = file.metadata().map_err(|_| 503u16)?;
        let blocks = bytes
            .chunks(BLOCK)
            .map(|b| format!("{:x}", Sha256::digest(b)))
            .collect::<Vec<_>>();
        record[name] = json!({"dev":meta.dev(),"ino":meta.ino(),"blocks":blocks});
        persist(&record)?;
        if name == ASSETS[0] {
            pause(UNLINKED)?;
        }
        fence(worker, cx)?;
        if identity(stage, true)? != record[""]
            || identity(&stage.join("240p"), true)? != record["240p"]
        {
            return Err(503);
        }
        link(&file, &path)?;
        if name == ASSETS[0] {
            pause(PARTIAL)?;
        }
        if name == ASSETS[2] {
            segment = Some(file);
        }
    }
    pause(BEFORE_SPAWN)?;
    for name in ["", "240p", ASSETS[0], ASSETS[1], ASSETS[2]]
        .into_iter()
        .chain(caption.map(|_| CAPTION))
    {
        let path = if name.is_empty() {
            stage.to_owned()
        } else {
            stage.join(name)
        };
        if identity(&path, matches!(name, "" | "240p"))? != record[name] {
            return Err(503);
        }
    }
    if stage.read_dir().map_err(|_| 503u16)?.count() != 2
        || stage.join("240p").read_dir().map_err(|_| 503u16)?.count()
            != 2 + usize::from(caption.is_some())
    {
        return Err(503);
    }
    record.as_object_mut().unwrap().remove("initializing");
    record["encoding"] = json!(true);
    persist(&record)?;
    fence(worker, cx)?;
    segment.ok_or(503)
}
