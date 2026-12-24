//! Native host manifest (JSON) compatible in shape with host_optimized.mjs manifest.
use crate::error::{CoreError, CoreResult, CORRUPT_MANIFEST};
use crate::message::value_as_int;
use crate::meta::Meta;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

pub const FORMAT: &str = "ozma-discord-channel-host/1";
pub const VERSION: u32 = 1;
pub const WRAP_WIDTH: u32 = 72;
pub const REPLY_SNIPPET_CELLS: u32 = 40;
pub const READ_AHEAD: usize = 4;

#[derive(Clone, Debug)]
pub struct ChannelManifest {
    pub message_count: u32,
    pub total_rows: u32,
    pub payload_bytes: u32,
    pub transcript_crc32: u32,
    pub index_bytes: u64,
    pub index_crc32: u32,
}

#[derive(Clone, Debug)]
pub struct Manifest {
    pub format: String,
    pub version: u32,
    pub wrap_width: u32,
    pub reply_snippet_cells: u32,
    pub read_ahead: u32,
    pub channels: HashMap<String, ChannelManifest>,
    pub total_messages: u64,
    pub total_rows: u64,
}

impl Manifest {
    pub fn from_json_str(raw: &str, meta: &Meta) -> CoreResult<Manifest> {
        let v: Value = serde_json::from_str(raw).map_err(|e| {
            CoreError::new(CORRUPT_MANIFEST, format!("manifest is not valid JSON: {e}"))
        })?;
        let obj = match v.as_object() {
            Some(o) => o,
            None => return Err(CoreError::new(CORRUPT_MANIFEST, "manifest format mismatch")),
        };
        let format = obj
            .get("format")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if format != FORMAT {
            return Err(CoreError::new(CORRUPT_MANIFEST, "manifest format mismatch"));
        }
        let ch_obj = match obj.get("channels").and_then(|c| c.as_object()) {
            Some(o) => o,
            None => return Err(CoreError::new(CORRUPT_MANIFEST, "manifest format mismatch")),
        };
        let mut channels = HashMap::new();
        for id in &meta.channel_ids {
            let m = match ch_obj.get(id).and_then(|x| x.as_object()) {
                Some(m) => m,
                None => {
                    return Err(CoreError::new(
                        CORRUPT_MANIFEST,
                        format!("manifest missing channel {id}"),
                    ))
                }
            };
            let get_req = |key: &str| -> CoreResult<u32> {
                match m.get(key).and_then(value_as_int) {
                    Some(x) if (0..=u32::MAX as i64).contains(&x) => Ok(x as u32),
                    _ => Err(CoreError::new(
                        CORRUPT_MANIFEST,
                        format!("manifest missing channel {id}"),
                    )),
                }
            };
            let message_count = get_req("messageCount")?;
            let total_rows = get_req("totalRows")?;
            let payload_bytes = get_req("payloadBytes")?;
            let transcript_crc32 = get_req("transcriptCrc32")?;
            let index_bytes = m
                .get("indexBytes")
                .and_then(value_as_int)
                .filter(|x| *x >= 0)
                .map(|x| x as u64)
                .unwrap_or(0);
            let index_crc32 = m
                .get("indexCrc32")
                .and_then(value_as_int)
                .filter(|x| (0..=u32::MAX as i64).contains(x))
                .map(|x| x as u32)
                .unwrap_or(0);
            channels.insert(
                id.clone(),
                ChannelManifest {
                    message_count,
                    total_rows,
                    payload_bytes,
                    transcript_crc32,
                    index_bytes,
                    index_crc32,
                },
            );
        }
        let wrap_width = obj
            .get("wrapWidth")
            .and_then(value_as_int)
            .filter(|x| *x > 0)
            .map(|x| x as u32)
            .unwrap_or(WRAP_WIDTH);
        let reply_snippet_cells = obj
            .get("replySnippetCells")
            .and_then(value_as_int)
            .filter(|x| *x > 0)
            .map(|x| x as u32)
            .unwrap_or(REPLY_SNIPPET_CELLS);
        let read_ahead = obj
            .get("readAhead")
            .and_then(value_as_int)
            .filter(|x| *x >= 0)
            .map(|x| x as u32)
            .unwrap_or(READ_AHEAD as u32);
        let version = obj
            .get("version")
            .and_then(value_as_int)
            .map(|x| x as u32)
            .unwrap_or(VERSION);
        let mut total_messages = 0u64;
        let mut total_rows = 0u64;
        for c in channels.values() {
            total_messages += c.message_count as u64;
            total_rows += c.total_rows as u64;
        }
        Ok(Manifest {
            format,
            version,
            wrap_width,
            reply_snippet_cells,
            read_ahead,
            channels,
            total_messages,
            total_rows,
        })
    }

    pub fn to_json_value(&self, channel_order: &[String]) -> Value {
        let mut ch = Map::new();
        for id in channel_order {
            if let Some(m) = self.channels.get(id) {
                ch.insert(
                    id.clone(),
                    json!({
                        "messageCount": m.message_count,
                        "totalRows": m.total_rows,
                        "payloadBytes": m.payload_bytes,
                        "transcriptCrc32": m.transcript_crc32,
                        "indexBytes": m.index_bytes,
                        "indexCrc32": m.index_crc32,
                    }),
                );
            }
        }
        json!({
            "format": self.format,
            "version": self.version,
            "wrapWidth": self.wrap_width,
            "replySnippetCells": self.reply_snippet_cells,
            "readAhead": self.read_ahead,
            "channels": Value::Object(ch),
            "totals": { "messages": self.total_messages, "totalRows": self.total_rows },
        })
    }

    pub fn to_json_string(&self, channel_order: &[String]) -> String {
        let mut s = serde_json::to_string_pretty(&self.to_json_value(channel_order))
            .unwrap_or_else(|_| "{}".to_string());
        s.push('\n');
        s
    }
}
