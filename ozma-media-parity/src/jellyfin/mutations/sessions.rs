//! Synthetic playback sessions share Python's rows and the marked writer's transaction.
use super::{digest, Error, FixtureWriter, Result};
use rusqlite::{params, Transaction};
use std::{fs::File, io::Read};

const MAX_TICKS: i64 = 100_000_000_000_000;
const IDLE: i64 = 12 * 3600;

pub struct NewSession<'a> {
    pub item: &'a str,
    pub offer: &'a str,
    pub grant: &'a str,
    pub device_id: &'a str,
    pub device_name: &'a str,
    pub duration_ticks: Option<i64>,
}

#[derive(Clone, Copy)]
pub enum SessionEvent {
    Start {
        position: Option<i64>,
        paused: Option<bool>,
    },
    Progress {
        position: Option<i64>,
        paused: Option<bool>,
    },
    Stop,
}

fn uuid4() -> Result<String> {
    let mut bytes = [0; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| Error::Entropy)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

fn active(tx: &Transaction<'_>, viewer: &str, hash: &str, now: i64) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM compat_tokens WHERE token_hash=? AND user_id=?
        AND revoked_at IS NULL AND expires_at>?)",
        params![hash, viewer, now],
        |r| r.get(0),
    )?)
}

impl FixtureWriter {
    /// Allocate once, as in PlaybackInfo. Playing events never allocate sessions.
    pub fn create_playback_session(&mut self, token: &str, spec: NewSession<'_>) -> Result<String> {
        let hash = digest(token).ok_or(Error::Invalid)?;
        self.write(|tx, viewer, now| Self::insert_session(tx, viewer, &hash, now, spec))
    }

    pub(super) fn insert_session(
        tx: &Transaction<'_>,
        viewer: &str,
        hash: &str,
        now: i64,
        spec: NewSession<'_>,
    ) -> Result<String> {
        if spec
            .duration_ticks
            .is_some_and(|n| !(0..=MAX_TICKS).contains(&n))
            || [spec.item, spec.offer, spec.grant]
                .iter()
                .any(|s| s.trim().is_empty())
        {
            return Err(Error::Invalid);
        }
        if !active(tx, viewer, hash, now)? {
            return Err(Error::Invalid);
        }
        tx.execute(
            "UPDATE compat_sessions SET state='stopped',stopped_at=?1,updated_at=?1
                WHERE user_id=?2 AND state!='stopped' AND updated_at<?3",
            params![now, viewer, now - IDLE],
        )?;
        tx.execute(
            "DELETE FROM compat_sessions WHERE user_id=? AND state='stopped' AND stopped_at<?",
            params![viewer, now - 30 * 86400],
        )?;
        let count: i64 = tx.query_row(
            "SELECT count(*) FROM compat_sessions WHERE user_id=? AND state!='stopped'",
            [viewer],
            |r| r.get(0),
        )?;
        if count >= 32 {
            return Err(Error::Limit);
        }
        let id = uuid4()?;
        tx.execute(
            "INSERT INTO compat_sessions(session_id,token_hash,user_id,item_id,offer_id,grant_id,
                device_id,device_name,started_at,updated_at,duration_ticks,state)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?9,?10,'created')",
            params![
                id,
                hash,
                viewer,
                spec.item,
                spec.offer,
                spec.grant,
                spec.device_id.chars().take(128).collect::<String>(),
                spec.device_name.chars().take(128).collect::<String>(),
                now,
                spec.duration_ticks
            ],
        )?;
        Ok(id)
    }

    /// Both Playing and Playing/Progress pass start=True in the Python routes.
    /// A stale event can retire an idle session but cannot restart it.
    pub fn playback_event(
        &mut self,
        token: &str,
        id: &str,
        item: &str,
        event: SessionEvent,
    ) -> Result<bool> {
        let Some(hash) = digest(token) else {
            return Ok(false);
        };
        self.write(|tx,viewer,now| {
            if !active(tx,viewer,&hash,now)? {return Ok(false);}
            let expired=tx.execute("UPDATE compat_sessions SET state='stopped',stopped_at=?1,updated_at=?1
                WHERE session_id=?2 AND user_id=?3 AND token_hash=?4 AND item_id=?5
                AND state!='stopped' AND updated_at<?6",params![now,id,viewer,hash,item,now-IDLE])?;
            if expired!=0 {return Ok(false);}
            let changed=match event {
                SessionEvent::Stop => tx.execute("UPDATE compat_sessions SET state='stopped',stopped_at=?1,updated_at=?1
                    WHERE session_id=?2 AND user_id=?3 AND token_hash=?4 AND item_id=?5 AND state!='stopped'",
                    params![now,id,viewer,hash,item])?,
                SessionEvent::Start{position,paused} | SessionEvent::Progress{position,paused} => {
                    if position.is_some_and(|n|!(0..=MAX_TICKS).contains(&n)) {return Err(Error::Invalid);}
                    tx.execute("UPDATE compat_sessions SET state='playing',updated_at=?1,
                        position_ticks=min(coalesce(?2,position_ticks),coalesce(duration_ticks,?3)),
                        is_paused=coalesce(?4,is_paused)
                        WHERE session_id=?5 AND user_id=?6 AND token_hash=?7 AND item_id=?8 AND state!='stopped'",
                        params![now,position,MAX_TICKS,paused,id,viewer,hash,item])?
                }
            };
            Ok(changed==1)
        })
    }
}
