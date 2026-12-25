// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! The binding commit is the decision point. Never issue a replacement ticket.
use super::*;

fn storage<T>(result: rusqlite::Result<T>) -> Result<T, u16> {
    result.map_err(|_| 503)
}

pub(in super::super) fn recover(worker: &Writer, cx: &Cx) -> Result<(), u16> {
    fence(worker, cx)?;
    let db = database(&worker.root)?;
    let mut compat = storage(compat(&worker.root))?;
    storage(compat.busy_timeout(Duration::from_millis(50)))?;
    let tx = storage(compat.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let owner = storage(
        db.query_row(
            "SELECT hls,generation,seal,grant_id FROM fixture_transcode_owner WHERE slot=1",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional(),
    )?;
    let link = storage(
        tx.query_row(
            "SELECT hls,phase FROM fixture_transcode_link WHERE slot=1",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional(),
    )?;
    let Some((id, generation, raw, grant)) = owner else {
        return if link.is_none() { Ok(()) } else { Err(503) };
    };
    if !valid_id(&id)
        || matches!(id.as_str(), SESSION | ticket::SIBLING)
        || generation == 0
        || generation > worker.generation
    {
        return Err(503);
    }
    let dir = worker.root.join("hls").join(&id);
    let (size, p) = inspect(&dir).ok_or(503u16)?;
    let mut seal = crate::wire::strict_parse(&raw).map_err(|_| 503u16)?;
    if seal["generation"] != generation {
        return Err(503);
    }
    seal["generation"] = json!(worker.generation);
    if publication::seal(worker, &id, &dir, &p)? != seal
        || pins(&worker.root, &id).as_ref() != Some(&p)
    {
        return Err(503);
    }
    let valid: bool = storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM media_hls_sessions WHERE session_id=?1 AND principal_scope=?2
        AND offer_id=?3 AND grant_id=?4 AND package_root=?5 AND state='ready' AND total_bytes=?6)
        AND NOT EXISTS(SELECT 1 FROM media_hls_sessions WHERE package_root=?5 AND session_id!=?1)",
        params![id, SCOPE, OFFER, grant, dir.to_str(), size],
        |r| r.get(0),
    ))?;
    if !valid {
        return Err(503);
    }
    let attached:bool=storage(tx.query_row("SELECT EXISTS(SELECT 1 FROM compat_session_hls WHERE hls_session_id=? OR play_session_id=(SELECT play FROM fixture_transcode_link))",[&id],|r|r.get(0)))?;
    if let Some((hls, phase)) = link {
        if hls != id || attached != (phase == "bound") {
            return Err(503);
        }
        validate(&tx, &id, &grant, &phase)?;
        if phase == "bound" {
            let (created, expires): (String, String) = storage(db.query_row(
                "SELECT created_at,s.expires_at FROM media_hls_sessions s JOIN fixture_transcode_owner o
                 ON o.hls=s.session_id AND o.expires_at=s.expires_at WHERE s.session_id=?",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            ))?;
            let parse = |s: &str| {
                DateTime::parse_from_rfc3339(s)
                    .map(|t| t.timestamp_millis())
                    .map_err(|_| 503u16)
            };
            let deadline = parse(&expires)?;
            if parse(&created)?.checked_add(14_400_000) != Some(deadline) {
                return Err(503);
            }
            if storage(clock(&worker.root))?
                .unwrap_or_else(Utc::now)
                .timestamp_millis()
                < deadline
            {
                return Ok(());
            }
            // Expiry belongs to the package, not to its login, ticket or session.
            // Leave the latter for the compatibility runtime's lazy TTL rules.
            if storage(tx.execute(
                "DELETE FROM compat_session_hls WHERE hls_session_id=? AND
                play_session_id=(SELECT play FROM fixture_transcode_link WHERE phase='bound')",
                [&id],
            ))? != 1
            {
                return Err(503);
            }
        }
        if phase == "issued" {
            // Both rows came from one transaction. Remove exactly that unpublished
            // pair; other tickets for the same viewer/item may still be live.
            for sql in ["DELETE FROM compat_sessions WHERE session_id=(SELECT play FROM fixture_transcode_link)",
                "DELETE FROM compat_stream_tickets WHERE ticket_hash=(SELECT ticket FROM fixture_transcode_link)"]{
                if storage(tx.execute(sql,[]))?!=1{return Err(503);}
            }
        }
        if storage(tx.execute("DELETE FROM fixture_transcode_link WHERE hls=?", [&id]))? != 1 {
            return Err(503);
        }
    } else if attached {
        return Err(503);
    }
    fence(worker, cx)?;
    storage(tx.commit())?;
    // Until native retirement commits the owner alone suffices for retry.
    // Retirement atomically transfers cleanup to fixture_hls_reservation.
    publication::checkpoint(&worker.root, "private/jf-detached.sock", &id)?;
    publication::close_owned(worker, cx, &id, Some(&seal))
}

fn validate(tx: &Transaction, id: &str, grant: &str, phase: &str) -> Result<(), u16> {
    let valid:bool=storage(tx.query_row("SELECT EXISTS(SELECT 1 FROM fixture_transcode_link l
        JOIN compat_item_ids i ON i.compat_id=l.item AND i.user_id=l.viewer
        LEFT JOIN compat_sessions s ON s.session_id=l.play
        LEFT JOIN compat_stream_tickets t ON t.ticket_hash=l.ticket
        LEFT JOIN compat_session_hls h ON h.play_session_id=l.play
        WHERE l.hls=? AND l.viewer=? AND l.offer=? AND l.grant_id=? AND i.principal_scope=?
        AND i.provider='jellyfin' AND i.provider_item_id='fx-zero'
        AND ((l.phase='pending' AND l.ticket IS NULL AND l.play IS NULL) OR
          (s.token_hash=l.login AND s.item_id=l.item AND s.user_id=l.viewer AND s.offer_id=l.offer AND s.grant_id=l.grant_id
          AND (l.phase='stopped' AND s.state='stopped' OR l.phase='bound' AND h.hls_session_id=l.hls OR
            l.phase='issued' AND s.state='created' AND t.token_hash=l.login AND t.item_id=l.item
            AND t.user_id=l.viewer AND t.offer_id=l.offer AND t.grant_id=l.grant_id))))",
        params![id,USER,OFFER,grant,SCOPE],|r|r.get(0)))?;
    if !valid || !matches!(phase, "pending" | "issued" | "bound" | "stopped") {
        return Err(503);
    }
    Ok(())
}
