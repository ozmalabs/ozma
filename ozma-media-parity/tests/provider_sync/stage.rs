// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use chrono::{DateTime, TimeDelta};
use rusqlite::{
    params, Connection, Error::InvalidQuery, OptionalExtension, Result, Transaction,
    TransactionBehavior,
};
use shadow::ShadowCatalogItem;
fn since(db: &Connection, scope: &str, force_full: bool) -> Result<Option<String>> {
    let cursor: Option<String> = db
        .query_row(
            "SELECT cursor FROM media_sync_state WHERE provider='jellyfin' AND principal_scope=?
             AND state='complete' AND last_full_scan_at IS NOT NULL AND cursor IS NOT NULL",
            [&scope],
            |r| r.get(0),
        )
        .optional()?;
    Ok(cursor
        .filter(|_| !force_full)
        .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
        .map(|t| (t - TimeDelta::seconds(300)).to_rfc3339()))
}
pub struct Stage<'a> {
    check: &'a (dyn Fn(&Connection) -> Result<()> + Sync),
    run: &'a str,
    db: &'a mut Connection,
    scope: String,
}
impl Stage<'_> {
    pub fn verify(&self) -> Result<()> {
        (self.check)(self.db)
    }
    fn write<T>(&mut self, f: impl FnOnce(&Transaction<'_>, &str, &str) -> Result<T>) -> Result<T> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        (self.check)(&tx)?;
        let result = f(&tx, &self.scope, self.run)?;
        (self.check)(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    pub fn begin(&mut self, count: usize) -> Result<()> {
        self.write(|tx, scope, run| {
            tx.execute(
                "INSERT INTO media_scan_generations(provider,principal_scope,generation_id,expected_count,started_at)
                 VALUES('jellyfin',?,?,?,?)", params![scope, run, count, NOW],
            )?;
            Ok(())
        })
    }

    pub fn push(
        &mut self,
        item: &ShadowCatalogItem,
        saved: Option<&str>,
        year: Option<i64>,
    ) -> Result<()> {
        let user = item.provider_user_data.as_ref().ok_or(InvalidQuery)?;
        let ids = json!({(TMDB):item.work_id.strip_prefix("movie:tmdb:").ok_or(InvalidQuery)?});
        let mut raw = json!({"Id":item.provider_item_id,"Name":item.title,"Type":"Movie","ProviderIds":ids,
            "UserData":{"Played":user.played,"PlaybackPositionTicks":user.position_ticks},"RunTimeTicks":item.provider_runtime_ticks});
        if let Some(date) = saved {
            raw["DateLastSaved"] = json!(date);
        }
        assert!(contained(raw.to_string().as_bytes()));
        self.write(|tx, scope, run| {
            if item.principal_scope != scope { return Err(InvalidQuery); }
            tx.execute(
                "INSERT INTO media_scan_items(provider,principal_scope,generation_id,provider_item_id,
                 title,title_key,media_type,provider_ids,raw_reference,source_revision,observed_at,release_year)
                 VALUES('jellyfin',?,?,?,?,?,'movie',?,?,?,?,?)",
                params![scope, run, item.provider_item_id, item.title, item.title.to_ascii_lowercase(),
                    ids.to_string(), raw.to_string(), item.source_revision, NOW,year],
            )?;
            Ok(())
        })
    }

    fn finish(
        &mut self,
        full: bool,
        outcome: std::result::Result<String, reader::Failure>,
    ) -> Result<Value> {
        self.write(|tx, scope, run| {
            let (summary, changed) = match outcome {
                Ok(cursor) => publish(tx, scope, run, full, &cursor)?,
                Err(error) => {
                    let (state, reason) = match error {
                        reader::Failure::Storage => return Err(InvalidQuery),
                        reader::Failure::Revoked => ("revoked", "credential_revoked"),
                        reader::Failure::Unavailable => ("unavailable", "provider_unavailable"),
                    };
                    tx.execute("UPDATE provider_media_items SET freshness='unknown'
                        WHERE provider='jellyfin' AND principal_scope=? AND freshness='fresh'",[scope])?;
                    tx.execute("INSERT INTO media_sync_state(provider,principal_scope,checked_at,state,error,snapshot_revision)
                        VALUES('jellyfin',?,?,?,?,1) ON CONFLICT(provider,principal_scope) DO UPDATE SET
                        checked_at=excluded.checked_at,state=excluded.state,error=excluded.error,snapshot_revision=snapshot_revision+1",
                        params![scope,NOW,state,reason])?;
                    (Value::Null, true)
                }
            };
            tx.execute("INSERT INTO media_scope_revisions(principal_scope,revision) VALUES(?,1)
                ON CONFLICT(principal_scope) DO UPDATE SET revision=revision+?",params![scope,changed])?;
            tx.execute("DELETE FROM media_scan_generations WHERE provider='jellyfin'
                        AND principal_scope=? AND generation_id=?", [scope, run])?;
            Ok(summary)
        })
    }
}

fn publish(
    tx: &Transaction<'_>,
    scope: &str,
    run: &str,
    full: bool,
    cursor: &str,
) -> Result<(Value, bool)> {
    let expected: usize = tx.query_row(
        "SELECT expected_count FROM media_scan_generations
        WHERE provider='jellyfin' AND principal_scope=? AND generation_id=?",
        [scope, run],
        |r| r.get(0),
    )?;
    let received: usize = tx.query_row(
        "SELECT count(*) FROM media_scan_items
        WHERE provider='jellyfin' AND principal_scope=? AND generation_id=?",
        [scope, run],
        |r| r.get(0),
    )?;
    if received != expected {
        return Err(InvalidQuery);
    }
    let changed = full
        || tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM media_scan_items s LEFT JOIN provider_media_items p
         USING(provider,principal_scope,provider_item_id)
         WHERE s.provider='jellyfin' AND s.principal_scope=? AND s.generation_id=?
         AND (p.freshness IS NOT 'fresh' OR p.release_year IS NOT s.release_year OR p.raw_reference IS NOT s.raw_reference
              OR p.source_revision IS NOT s.source_revision))",
            [scope, run],
            |r| r.get::<_, bool>(0),
        )?;
    tx.execute("INSERT INTO provider_media_items(provider,principal_scope,provider_item_id,title,title_key,media_type,provider_ids,raw_reference,source_revision,observed_at,release_year,freshness)
        SELECT provider,principal_scope,provider_item_id,title,title_key,media_type,provider_ids,raw_reference,source_revision,observed_at,release_year,'fresh'
        FROM media_scan_items WHERE provider='jellyfin' AND principal_scope=? AND generation_id=?
        ON CONFLICT(provider,principal_scope,provider_item_id) DO UPDATE SET title=excluded.title,title_key=excluded.title_key,
        provider_ids=excluded.provider_ids,raw_reference=excluded.raw_reference,source_revision=excluded.source_revision,
        observed_at=excluded.observed_at,release_year=excluded.release_year,freshness='fresh'",[scope,run])?;
    let stale = if full {
        tx.execute("UPDATE provider_media_items SET freshness='stale' WHERE provider='jellyfin'
        AND principal_scope=?1 AND freshness!='stale' AND provider_item_id NOT IN
        (SELECT provider_item_id FROM media_scan_items WHERE provider='jellyfin' AND principal_scope=?1 AND generation_id=?2)",[scope,run])?
    } else {
        0
    };
    tx.execute("INSERT INTO media_sync_state(provider,principal_scope,cursor,completed_at,last_full_scan_at,last_full_scan_started_at,checked_at,state,snapshot_revision)
        VALUES('jellyfin',?1,?2,?3,?4,?4,?3,'complete',1) ON CONFLICT(provider,principal_scope) DO UPDATE SET
        cursor=?2,completed_at=?3,last_full_scan_at=coalesce(?4,last_full_scan_at),last_full_scan_started_at=coalesce(?4,last_full_scan_started_at),
        checked_at=?3,state='complete',error=NULL,snapshot_revision=snapshot_revision+?5",params![scope,cursor,NOW,full.then_some(NOW),changed])?;
    Ok((json!([full, received, stale]), changed))
}
