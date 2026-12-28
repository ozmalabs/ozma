// SPDX-License-Identifier: AGPL-3.0-only
//! Provider catalogue records, independent of playback and access policy.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// The exact MediaRouter `MediaItem` key. Kodi can reuse IDs across kinds.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Deserialize, Serialize)]
pub struct MediaId {
    pub source: String,
    pub kind: String,
    pub id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum MetadataValue {
    Title(String),
    Year(u16),
    ShowTitle(String),
    Season(u32),
    Episode(u32),
    Description(String),
    Genre(String),
    Language(String),
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct MediaMetadata {
    /// The record supplying this fact (e.g. the series for a show title).
    pub provenance: MediaId,
    #[serde(flatten)]
    pub value: MetadataValue,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssociationKind {
    Edition,
    Representation,
    Artwork,
    Subtitle,
    Audio,
    Related,
    Source,
    Series,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct MediaAssociation {
    pub kind: AssociationKind,
    /// Record asserting the link, which may differ from either endpoint.
    pub provenance: MediaId,
    pub target: MediaId,
}

/// Unfiltered provider data. Only the projection from [`Self::visible_to`]
/// implements serialization, so presenting a record requires a visibility set.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
pub struct OzmaMedia {
    pub identity: MediaId,
    pub metadata: Vec<MediaMetadata>,
    pub associations: Vec<MediaAssociation>,
}

#[derive(Debug, Serialize)]
pub struct VisibleOzmaMedia<'a> {
    pub identity: &'a MediaId,
    pub metadata: Vec<&'a MediaMetadata>,
    pub associations: Vec<&'a MediaAssociation>,
}

impl OzmaMedia {
    /// Use the caller's existing authorised IDs. Links never imply access.
    pub fn visible_to(&self, visible: &HashSet<MediaId>) -> Option<VisibleOzmaMedia<'_>> {
        if !visible.contains(&self.identity) {
            return None;
        }
        Some(VisibleOzmaMedia {
            identity: &self.identity,
            metadata: self
                .metadata
                .iter()
                .filter(|m| visible.contains(&m.provenance))
                .collect(),
            associations: self
                .associations
                .iter()
                .filter(|a| visible.contains(&a.provenance) && visible.contains(&a.target))
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(source: &str, kind: &str) -> MediaId {
        MediaId {
            source: source.into(),
            kind: kind.into(),
            id: "7".into(),
        }
    }

    #[test]
    fn checks_subject_fact_source_link_source_and_target_independently() {
        let episode = key("kodi", "episode");
        let series = key("kodi", "series");
        let other = key("jellyfin", "episode");
        let record = OzmaMedia {
            identity: episode.clone(),
            metadata: vec![
                MediaMetadata {
                    provenance: episode.clone(),
                    value: MetadataValue::Season(0),
                },
                MediaMetadata {
                    provenance: series.clone(),
                    value: MetadataValue::ShowTitle("Private".into()),
                },
            ],
            associations: vec![
                MediaAssociation {
                    kind: AssociationKind::Series,
                    provenance: episode.clone(),
                    target: series.clone(),
                },
                MediaAssociation {
                    kind: AssociationKind::Related,
                    provenance: other.clone(),
                    target: series.clone(),
                },
            ],
        };
        assert!(record
            .visible_to(&HashSet::from([series.clone(), other.clone()]))
            .is_none());
        let mut visible = HashSet::from([episode]);
        let view = record.visible_to(&visible).unwrap();
        assert_eq!(view.metadata, [&record.metadata[0]]);
        assert!(view.associations.is_empty());
        visible.insert(series);
        let view = record.visible_to(&visible).unwrap();
        assert_eq!(view.metadata, [&record.metadata[0], &record.metadata[1]]);
        assert_eq!(view.associations, [&record.associations[0]]);
        visible.insert(other);
        assert_eq!(record.visible_to(&visible).unwrap().associations.len(), 2);
    }
}
