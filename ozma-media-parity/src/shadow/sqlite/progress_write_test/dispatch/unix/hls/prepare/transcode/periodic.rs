// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! One joined timer per transcode worker. The private observer never drives ticks.
use super::*;

pub(super) const OBSERVER: &str = "private/jf-timer.sock";
pub(super) const BATCH: usize = 8;
pub(super) const HISTORY: i64 = 30 * 86400;

fn prune(worker: &Writer, cx: &Cx, at: i64) -> Result<[u8; 3], u16> {
    let mut db = compat(&worker.root).map_err(|_| 503u16)?;
    db.busy_timeout(Duration::from_millis(50))
        .map_err(|_| 503u16)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| 503u16)?;
    // Bound each indexed selection independently so a ticket backlog cannot
    // starve idle sessions or stopped history. Never strand an attached play.
    let tickets = tx.execute(
        "DELETE FROM compat_stream_tickets WHERE rowid IN (SELECT rowid FROM compat_stream_tickets
         WHERE user_id=?1 AND expires_at<=?2 ORDER BY expires_at LIMIT ?3)",
        params![USER,at,BATCH],
    ).map_err(|_|503u16)?;
    let idle = tx
        .execute(
            "UPDATE compat_sessions SET state='stopped',updated_at=?2,stopped_at=?2 WHERE rowid IN
         (SELECT rowid FROM compat_sessions WHERE user_id=?1 AND state IN ('created','playing')
          AND updated_at<?2-43200 LIMIT ?3)",
            params![USER, at, BATCH],
        )
        .map_err(|_| 503u16)?;
    let history = tx.execute(
        "DELETE FROM compat_sessions WHERE rowid IN (SELECT rowid FROM compat_sessions
         WHERE user_id=?1 AND state='stopped' AND stopped_at<?2-?4 ORDER BY stopped_at LIMIT ?3)
         AND NOT EXISTS(SELECT 1 FROM compat_session_hls WHERE play_session_id=compat_sessions.session_id)",
        params![USER,at,BATCH,HISTORY],
    ).map_err(|_|503u16)?;
    fence(worker, cx)?;
    tx.commit().map_err(|_| 503u16)?;
    Ok([tickets as u8, idle as u8, history as u8])
}

fn tick(worker: &Writer, cx: &Cx, at: i64) -> Result<[u8; 3], u16> {
    let _slot = worker.preparing.try_lock().map_err(|_| 409u16)?;
    // Finish a partially retired package before considering history deletion.
    fence(worker, cx)?;
    publication::recover(worker, cx, &mut database(&worker.root)?)?;
    recovery::recover(worker, cx)?;
    prune(worker, cx, at)
}

pub(in super::super::super::super) async fn start(
    worker: &Writer,
    cx: &Cx,
) -> Result<(), FaultError> {
    if !worker.root.join("private/connection/transcode").is_file() {
        return Ok(());
    }
    let denied = || FaultError::new(Fault::Conflict, "expiry timer unavailable");
    let path = worker.root.join(OBSERVER);
    let observer = if path.exists() {
        Some(UnixStream::connect(path).await.map_err(|_| denied())?)
    } else {
        None
    };
    let period = if observer.is_some() {
        Duration::from_millis(150)
    } else {
        Duration::from_secs(60)
    };
    let owner = worker.clone();
    let context = cx.clone();
    if !worker.streams.spawn(move |mut stop| async move {
        let mut timer = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {biased;
                _=stop.changed()=>break,
                _=timer.tick()=>{}
            }
            let at = now(&owner.root).unwrap_or_default();
            let result = if at == 0 {
                Err(503)
            } else {
                tick(&owner, &context, at)
            };
            if let Some(socket) = &observer {
                let mut frame = [0; 12];
                frame[..8].copy_from_slice(&at.to_be_bytes());
                match result {
                    Ok(counts) => {
                        frame[8] = b'T';
                        frame[9..].copy_from_slice(&counts);
                    }
                    Err(409) => frame[8] = b'B',
                    _ => frame[8] = b'F',
                }
                let _ = socket.try_write(&frame);
            }
        }
        if let Some(socket) = observer {
            let _ = socket.try_write(&[b'S'; 12]);
        }
    }) {
        return Err(denied());
    }
    Ok(())
}
