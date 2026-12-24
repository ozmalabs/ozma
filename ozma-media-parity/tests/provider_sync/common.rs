// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{io::AsyncWriteExt, time::timeout};
const NOW: &str = "2026-01-01T12:00:00+00:00";
const SAVED: &str = "2026-01-01T12:01:00+00:00";
const FIELDS: &str = concat!(
    "ProductionYear,DateCreated,DateLastSaved,Overview,Genres,Tags,Studios,People,ImageTags,",
    "BackdropImageTags,OriginalTitle,SortName,OfficialRating,CommunityRating,PremiereDate,",
    "RunTimeTicks,ProviderIds,UserData,IndexNumber,ParentIndexNumber,SeriesId,SeasonId,",
    "SeriesName,SeasonName,ParentId"
);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Viewer {
    Alice,
    Bob,
}

impl Viewer {
    fn name(self) -> &'static str {
        match self {
            Self::Alice => "alice",
            Self::Bob => "bob",
        }
    }

    fn token(self) -> &'static str {
        match self {
            Self::Alice => "synthetic-A.alpha_1~",
            Self::Bob => "synthetic-B.beta_2~",
        }
    }

    fn scope(self) -> String {
        match self {
            Self::Alice => ALICE_SCOPE.into(),
            Self::Bob => "viewer:bob".into(),
        }
    }
}

fn contained(bytes: &[u8]) -> bool {
    [
        Viewer::Alice.token(),
        Viewer::Bob.token(),
        "private-sentinel",
        "MediaBrowser ",
    ]
    .iter()
    .all(|s| !bytes.windows(s.len()).any(|w| w == s.as_bytes()))
}
