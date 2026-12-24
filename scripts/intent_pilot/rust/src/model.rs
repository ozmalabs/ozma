use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

use crate::error::{err, Result};

/// Fixed synthetic tenant for this pilot fixture.
pub const TENANT: &str = "demo";
pub const MAX_TEXT_BYTES: usize = 4096;
pub const MAX_AUTHOR_BYTES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Row {
    pub id: u64,
    pub revision: u64,
    pub author: String,
    pub text: String,
}

impl Row {
    pub fn validate(&self) -> Result<()> {
        if self.id == 0 {
            return Err(err("row id must be positive"));
        }
        if self.revision == 0 {
            return Err(err("row revision must be positive"));
        }
        if self.author.is_empty() || self.author.len() > MAX_AUTHOR_BYTES {
            return Err(err("row author is empty or oversized"));
        }
        if self.text.len() > MAX_TEXT_BYTES {
            return Err(err("row text is oversized"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Snapshot {
    pub tenant: String,
    pub channel: String,
    pub seq: u64,
    pub rows: Vec<Row>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryResponse {
    pub tenant: String,
    pub channel: String,
    pub seq: u64,
    pub rows: Vec<Row>,
    pub next: Option<String>,
}

struct NextCursor(Option<String>);

impl<'de> Deserialize<'de> for NextCursor {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct CursorVisitor;

        impl<'de> Visitor<'de> for CursorVisitor {
            type Value = NextCursor;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a cursor string or null")
            }

            fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(NextCursor(None))
            }

            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(NextCursor(None))
            }

            fn visit_some<D>(self, d: D) -> std::result::Result<Self::Value, D::Error>
            where
                D: Deserializer<'de>,
            {
                d.deserialize_any(self)
            }

            fn visit_str<E: de::Error>(self, value: &str) -> std::result::Result<Self::Value, E> {
                Ok(NextCursor(Some(value.to_owned())))
            }
        }

        // A missing `next` field is rejected because NextCursor has no default.
        deserializer.deserialize_option(CursorVisitor)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryWire {
    tenant: String,
    channel: String,
    seq: u64,
    rows: Vec<Row>,
    next: NextCursor,
}

impl<'de> Deserialize<'de> for HistoryResponse {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = HistoryWire::deserialize(deserializer)?;
        Ok(HistoryResponse {
            tenant: wire.tenant,
            channel: wire.channel,
            seq: wire.seq,
            rows: wire.rows,
            next: wire.next.0,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Event {
    Edit { seq: u64, row: Row },
    Delete { seq: u64, id: u64 },
    Add { seq: u64, row: Row },
}

impl Event {
    pub fn seq(&self) -> u64 {
        match self {
            Event::Edit { seq, .. } | Event::Delete { seq, .. } | Event::Add { seq, .. } => *seq,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsResponse {
    pub tenant: String,
    pub channel: String,
    pub events: Vec<Event>,
}

pub fn parse_history(value: Value) -> Result<HistoryResponse> {
    serde_json::from_value(value).map_err(|e| err(format!("invalid history response: {e}")))
}

pub fn parse_events(value: Value) -> Result<EventsResponse> {
    serde_json::from_value(value).map_err(|e| err(format!("invalid events response: {e}")))
}
