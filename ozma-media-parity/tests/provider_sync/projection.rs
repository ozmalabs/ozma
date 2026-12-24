// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use reader::convert;
/// Independently project committed rows after Python has reopened the index.
pub(super) fn check_projection(db: &rusqlite::Connection, viewer: Viewer, observed: &Value) {
    use rusqlite::OptionalExtension;
    use shadow::{
        project_progress, ShadowCallAuth, ShadowProgress, ShadowSnapshot, ShadowViewerBinding,
    };
    let scope = viewer.scope();
    let mut stmt=db.prepare("SELECT raw_reference, freshness, observed_at, source_revision
        FROM provider_media_items WHERE provider='jellyfin' AND principal_scope=? ORDER BY provider_item_id").unwrap();
    let items = stmt
        .query_map([&scope], |r| {
            let raw: String = r.get(0)?;
            let mut item = convert(viewer, &serde_json::from_str(&raw).unwrap()).unwrap();
            item.freshness = r.get(1)?;
            item.observed_at = Some(r.get(2)?);
            assert_eq!(item.source_revision, r.get::<_, String>(3)?);
            Ok(item)
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let native = db
        .query_row(
            "SELECT work_id,edition_id,position_ms,duration_ms,watched,updated_at
        FROM media_playback_progress WHERE principal_scope=?",
            [&scope],
            |r| {
                Ok(ShadowProgress {
                    principal_scope: scope.clone(),
                    work_id: r.get(0)?,
                    edition_id: r.get(1)?,
                    position_ms: r.get(2)?,
                    duration_ms: r.get(3)?,
                    watched: r.get(4)?,
                    updated_at: r.get(5)?,
                    updated_at_ms: 0,
                })
            },
        )
        .optional()
        .unwrap();
    let snapshot = ShadowSnapshot {
        viewer: ShadowViewerBinding {
            principal_scope: scope,
            principal_user_id: viewer.name().into(),
        },
        now_ms: 0,
        catalog_items: items,
        delivery_offers: vec![],
        offer_grants: vec![],
        playback_sessions: vec![],
        progress: native.into_iter().collect(),
    };
    let auth = ShadowCallAuth {
        authenticated: true,
        principal_kind: Some("user".into()),
        principal_id: Some(viewer.name().into()),
        auth_method: Some("jwt".into()),
        scopes: vec!["read".into()],
    };
    let read = |work: &str, id: &str| {
        let response = project_progress(
            &snapshot,
            &auth,
            &format!("work_id={work}&edition_id=jellyfin:{id}&provider_item_id={id}"),
        );
        assert_eq!(response.status, 200);
        response.body
    };
    assert_eq!(read("movie:tmdb:101", "a")["progress"], observed["native"]);
    for (i, item) in snapshot.catalog_items.iter().enumerate() {
        assert_eq!(
            read(&item.work_id, &item.provider_item_id)["provider_progress"],
            observed["items"][i][4]
        );
    }
}
