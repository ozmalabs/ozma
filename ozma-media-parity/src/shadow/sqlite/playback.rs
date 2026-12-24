// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::{authorization, SyntheticIndex};
use crate::shadow::{
    project_playback_with, valid_identifier, valid_token_text, ShadowCallAuth,
    ShadowPlaybackSession, ShadowProjectedResponse, ShadowSnapshot,
};
use rusqlite::{Error, OptionalExtension, Result, Row, Transaction};
use std::collections::BTreeMap;

// Shared with the disposable Python registry. Lease time is monotonic seconds,
// independent of the wall clock used to select grants and evidence.
const NOW: f64 = 1100.0;
const BOOT: &str = "11111111-1111-4111-8111-111111111111";

impl SyntheticIndex {
    pub fn project_playback(
        &self,
        index: &Self,
        snapshot: &ShadowSnapshot,
        auth: &ShadowCallAuth,
        query: &str,
    ) -> ShadowProjectedResponse {
        if let Err(response) = crate::shadow::authorize_viewer(snapshot, auth) {
            return response;
        }
        self.checked_playback(index, snapshot, auth, query)
            .unwrap_or_else(|_| {
                ShadowProjectedResponse::detail(503, "Media playback authorization is unavailable")
            })
    }

    fn checked_playback(
        &self,
        index: &Self,
        snapshot: &ShadowSnapshot,
        auth: &ShadowCallAuth,
        query: &str,
    ) -> Result<ShadowProjectedResponse> {
        let mut db = index.open("progress.sqlite")?;
        let version = Self::version(&db)?;
        let tx = db.transaction()?;
        let live = authorization::load(&tx, &snapshot.viewer)?;
        tx.commit()?;
        let response = self.project_owner(&live, auth, query);
        if response.status != 200 {
            return Ok(response);
        }
        // A private test rendezvous can force a commit between selection and
        // revalidation. Neither the path nor the decision comes from HTTP.
        if std::path::Path::new("recheck.sock")
            .try_exists()
            .map_err(|_| Error::InvalidQuery)?
        {
            use std::io::Read;
            let mut barrier = std::os::unix::net::UnixStream::connect("recheck.sock")
                .map_err(|_| Error::InvalidQuery)?;
            barrier
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .map_err(|_| Error::InvalidQuery)?;
            barrier
                .read_exact(&mut [0])
                .map_err(|_| Error::InvalidQuery)?;
        }
        // A second transaction sees a fresh clock and any intervening WAL
        // commit. data_version also detects a change followed by restoration.
        let mut fresh = index.open("progress.sqlite")?;
        let tx = fresh.transaction()?;
        let current = authorization::load(&tx, &snapshot.viewer)?;
        tx.commit()?;
        let checked = self.project_owner(&current, auth, query);
        if Self::version(&db)? != version || checked != response {
            return Ok(ShadowProjectedResponse::detail(
                403,
                "Playback grant is no longer active",
            ));
        }
        Ok(response)
    }

    fn project_owner(
        &self,
        snapshot: &ShadowSnapshot,
        auth: &ShadowCallAuth,
        query: &str,
    ) -> ShadowProjectedResponse {
        project_playback_with(snapshot, auth, query, |scope, user, id| {
            self.playback(snapshot, scope, user, id).map_err(|err| {
                let message = match err {
                    Error::InvalidQuery
                    | Error::InvalidColumnType(..)
                    | Error::IntegralValueOutOfRange(..) => {
                        "Playback owner session state is malformed"
                    }
                    _ => "Playback owner session is unavailable",
                };
                ShadowProjectedResponse::detail(503, message)
            })
        })
    }

    fn playback(
        &self,
        snapshot: &ShadowSnapshot,
        scope: &str,
        user: &str,
        id: &str,
    ) -> Result<Option<ShadowPlaybackSession>> {
        let mut db = self.open("playback.sqlite")?;
        let tx = db.transaction()?;
        check_schema(&tx)?;
        let generation: i64 = tx.query_row(
            "SELECT generation FROM main.playback_owner_meta WHERE singleton=1 AND schema_version=1
             AND boot_epoch COLLATE BINARY=? AND generation>=0
             AND (SELECT count(*) FROM main.playback_owner_meta)=1
             AND generation>=coalesce((SELECT max(generation) FROM main.playback_owner_sessions),0)",
            [BOOT], |r| r.get(0))?;
        // Check only the digest's storage type and size. Never materialize it.
        let result = tx.query_row(
            "SELECT owner_id,encoder_id,destination_id,offer_id,grant_id,state,generation,last_sequence,
                    position_ms,active,expired,invalidated,created_at,updated_at,expires_at,boot_epoch,
                    typeof(token_digest)='blob' AND length(token_digest)=32,
                    CASE WHEN length(CAST(offer_binding AS BLOB))<=1048576 THEN offer_binding END
             FROM main.playback_owner_sessions WHERE session_id COLLATE BINARY=?1
             AND principal_scope COLLATE BINARY=?2 AND principal_user_id COLLATE BINARY=?3",
            [id,scope,user], |row| {
                let mut s = decode(row, generation, snapshot)?;
                s.session_id = id.into();
                s.principal_scope = scope.into();
                s.principal_user_id = user.into();
                Ok(s)
            }).optional()?;
        tx.commit()?;
        Ok(result)
    }
}

fn check_schema(tx: &Transaction<'_>) -> Result<()> {
    for (name, expected) in [
        ("playback_owner_meta", "singleton:INTEGER:1,schema_version:INTEGER:0,generation:INTEGER:0,boot_epoch:TEXT:0"),
        ("playback_owner_sessions", concat!("session_id:TEXT:1,generation:INTEGER:0,token_digest:BLOB:0,",
            "principal_scope:TEXT:0,principal_user_id:TEXT:0,owner_id:TEXT:0,encoder_id:TEXT:0,",
            "destination_id:TEXT:0,offer_id:TEXT:0,grant_id:TEXT:0,offer_binding:TEXT:0,state:TEXT:0,",
            "last_sequence:INTEGER:0,position_ms:INTEGER:0,active:INTEGER:0,expired:INTEGER:0,",
            "invalidated:INTEGER:0,boot_epoch:TEXT:0,created_at:REAL:0,updated_at:REAL:0,expires_at:REAL:0")),
    ] {
        let layout: String = tx.query_row(
            "SELECT group_concat(name || ':' || type || ':' || pk, ',' ORDER BY cid)
             FROM pragma_table_xinfo(?1) WHERE hidden=0 AND EXISTS
             (SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name=?1)", [name], |r| r.get(0))?;
        if layout != expected { return Err(Error::InvalidQuery); }
    }
    Ok(())
}

fn flag(row: &Row<'_>, col: usize) -> Result<bool> {
    match row.get::<_, i64>(col)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Error::InvalidQuery),
    }
}

fn decode(row: &Row<'_>, maximum: i64, snapshot: &ShadowSnapshot) -> Result<ShadowPlaybackSession> {
    let mut session = ShadowPlaybackSession {
        session_id: String::new(),
        principal_scope: String::new(),
        principal_user_id: String::new(),
        owner_id: row.get(0)?,
        encoder_id: row.get(1)?,
        destination_id: row.get(2)?,
        offer_id: row.get(3)?,
        grant_id: Some(row.get(4)?),
        state: row.get(5)?,
        generation: row.get(6)?,
        sequence: match row.get(7)? {
            Some(0) => return Err(Error::InvalidQuery),
            value => value.unwrap_or(0),
        },
        position_ms: row.get(8)?,
        active: flag(row, 9)?,
        expired: flag(row, 10)?,
        invalidated: flag(row, 11)?,
        offer_binding_fingerprint: String::new(),
    };
    let created: f64 = row.get(12)?;
    let updated: f64 = row.get(13)?;
    let expires: f64 = row.get(14)?;
    let boot: String = row.get(15)?;
    let terminal = matches!(
        session.state.as_str(),
        "closed" | "lost" | "ended" | "failed"
    );
    if ![
        &session.owner_id,
        &session.encoder_id,
        &session.destination_id,
        &session.offer_id,
    ]
    .into_iter()
    .all(|v| valid_identifier(v))
        || !session.grant_id.as_deref().is_some_and(valid_token_text)
        || !(1..=maximum as u64).contains(&session.generation)
        || session.position_ms >= 1 << 53
        || !(terminal || matches!(session.state.as_str(), "opening" | "playing" | "paused"))
        || session.active == (terminal || session.expired || session.invalidated)
        || ![created, updated, expires].into_iter().all(f64::is_finite)
        || created > updated
        || created >= expires
        || !flag(row, 16)?
        || boot.len() != 36
        || !boot.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return Err(Error::InvalidQuery);
    }
    session.expired |= expires <= NOW || boot != BOOT;
    session.active &= !session.expired;
    session.offer_binding_fingerprint =
        binding_fingerprint(&row.get::<_, String>(17)?, &session.offer_id, snapshot)?;
    Ok(session)
}

// Python serializes a tagged tuple of eight (str, str) tuples. Only associate
// the snapshot fingerprint after exact field equality, including revision.
fn binding_fingerprint(text: &str, id: &str, snapshot: &ShadowSnapshot) -> Result<String> {
    let value = crate::wire::strict_parse(text).map_err(|_| Error::InvalidQuery)?;
    let mut fields = BTreeMap::new();
    let pairs = value["binding"][1].as_array().ok_or(Error::InvalidQuery)?;
    for pair in pairs {
        let key = pair[1][0][1].as_str().ok_or(Error::InvalidQuery)?;
        let val = pair[1][1][1].as_str().ok_or(Error::InvalidQuery)?;
        if pair != &serde_json::json!(["tuple", [["str", key], ["str", val]]])
            || fields.insert(key, val).is_some()
        {
            return Err(Error::InvalidQuery);
        }
    }
    if value != serde_json::json!({"version":1,"binding":["tuple",pairs]})
        || fields.len() != 8
        || fields.get("offer_id") != Some(&id)
    {
        return Err(Error::InvalidQuery);
    }
    if let Some(o) = snapshot
        .delivery_offers
        .iter()
        .find(|o| o.offer_id == id && o.principal_scope == snapshot.viewer.principal_scope)
    {
        for (key, expected) in [
            ("work_id", &o.work_id),
            ("edition_id", &o.edition_id),
            ("rendition_id", &o.rendition_id),
            ("provider", &o.provider),
            ("provider_item_id", &o.provider_item_id),
            ("principal_scope", &o.principal_scope),
            ("source_revision", &o.source_revision),
        ] {
            if *fields.get(key).ok_or(Error::InvalidQuery)? != expected {
                return Ok(String::new());
            }
        }
        return Ok(o.offer_fingerprint.clone());
    }
    Ok(String::new())
}
