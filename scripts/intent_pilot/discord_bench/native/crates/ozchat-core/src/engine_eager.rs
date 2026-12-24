//! Native eager baseline host: retains every parsed message and all eagerly derived
//! content (token blocks, rendered rows, embeds, attachments, reactions, reply links,
//! previews, indexes). Mirrors ../channel/src/host_baseline.mjs.
use crate::engine_lazy::{SwitchResult, ViewportResult};
use crate::error::*;
use crate::hash::sha256_hex;
use crate::message::{parse_message_json, parse_message_value, Message};
use crate::meta::{valid_channel_id, Meta};
use crate::render::*;
use crate::width::clip_row;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Default)]
struct EagerStore {
    messages: Vec<Message>,
    tokens: Vec<Body>,
    embed_parts: Vec<Option<EmbedPart>>,
    attachment_parts: Vec<Option<AttachmentPart>>,
    reaction_rows: Vec<Vec<String>>,
    counts: Vec<Counts>,
    rows: Vec<String>,
    row_starts: Vec<u32>,
    by_id: HashMap<String, usize>,
    previews: HashMap<String, String>,
    handles: HashMap<String, String>,
}

#[derive(Clone, Debug, Default)]
pub struct EagerCounters {
    pub messages_parsed: u64,
    pub rows_computed: u64,
    pub replies_resolved: u64,
    pub viewport_calls: u64,
    pub rows_clipped: u64,
    pub channel_switches: u64,
}

#[derive(Clone, Debug, Default)]
struct Retained {
    messages: u64,
    token_spans: u64,
    code_lines: u64,
    embeds: u64,
    attachment_previews: u64,
    attachment_preview_lines: u64,
    reaction_maps: u64,
    reaction_entries: u64,
    reply_links: u64,
    row_bytes: u64,
}

pub struct EagerEngine {
    pub meta: Meta,
    stores: HashMap<String, EagerStore>,
    ready: bool,
    active_id: Option<String>,
    counters: EagerCounters,
    retained: Retained,
}

impl EagerEngine {
    pub fn new(meta: Meta) -> Self {
        let mut stores = HashMap::new();
        for id in &meta.channel_ids {
            stores.insert(
                id.clone(),
                EagerStore {
                    row_starts: vec![0],
                    ..Default::default()
                },
            );
        }
        Self {
            meta,
            stores,
            ready: false,
            active_id: None,
            counters: EagerCounters::default(),
            retained: Retained::default(),
        }
    }

    fn require_store(&self, channel: &str) -> CoreResult<&EagerStore> {
        if !valid_channel_id(channel) {
            return Err(CoreError::new(
                INVALID_CHANNEL,
                format!("invalid channel id: {channel}"),
            ));
        }
        self.stores
            .get(channel)
            .ok_or_else(|| CoreError::new(UNKNOWN_CHANNEL, format!("unknown channel {channel}")))
    }

    pub fn append_value(&mut self, v: &Value) -> CoreResult<()> {
        if self.ready {
            return Err(CoreError::new(STATE, "host is finalized; cannot append"));
        }
        let msg = parse_message_value(v, &self.meta)?;
        self.append_parsed(msg)
    }

    pub fn append_json_line(&mut self, line: &str) -> CoreResult<()> {
        if self.ready {
            return Err(CoreError::new(STATE, "host is finalized; cannot append"));
        }
        let msg = parse_message_json(line, &self.meta)?;
        self.append_parsed(msg)
    }

    fn append_parsed(&mut self, msg: Message) -> CoreResult<()> {
        let handle = self
            .meta
            .user_map
            .get(&msg.author)
            .map(|u| u.handle.clone())
            .unwrap_or_else(|| "unknown".to_string());
        let (reply_line, reply_target): (Option<String>, Option<(String, String, String)>) = {
            let store = self.stores.get(&msg.channel).ok_or_else(|| {
                CoreError::new(UNKNOWN_CHANNEL, format!("unknown channel {}", msg.channel))
            })?;
            if store.by_id.contains_key(&msg.id) {
                return Err(CoreError::new(
                    INVALID_MESSAGE,
                    format!("duplicate message id {}", msg.id),
                ));
            }
            if let Some(rt) = &msg.reply_to {
                match store.by_id.get(rt) {
                    Some(&ti) => {
                        let target = &store.messages[ti];
                        let target_handle = store
                            .handles
                            .get(rt)
                            .cloned()
                            .unwrap_or_else(|| "unknown".to_string());
                        let preview = store.previews.get(rt).cloned().unwrap_or_default();
                        let line = reply_line_for(&target_handle, &preview);
                        (
                            Some(line.clone()),
                            Some((rt.clone(), target.author.clone(), target_handle)),
                        )
                    }
                    None => {
                        return Err(CoreError::new(
                            INVALID_MESSAGE,
                            format!(
                                "reply_to {} must reference an earlier message in the same channel",
                                rt
                            ),
                        ))
                    }
                }
            } else {
                (None, None)
            }
        };
        let _ = reply_target;
        let a = analyse_message(&msg, &self.meta, reply_line.as_deref());
        let preview = preview_text(&msg, &a.body);
        let rows_added = a.rows.len() as u64;
        let rows_for_bytes: u64 = a.rows.iter().map(|r| (r.len() + 16) as u64).sum();
        let att_previews = a
            .attachment_part
            .as_ref()
            .map(|p| p.previews as u64)
            .unwrap_or(0);
        let att_lines = a
            .attachment_part
            .as_ref()
            .map(|p| p.rows.len() as u64)
            .unwrap_or(0);
        let rkeys = match &msg.reactions {
            Some(k) if !a.reaction_rows.is_empty() => k.len() as u64,
            _ => 0,
        };
        let embeds_count = if a.embed_part.is_some() { 1 } else { 0 };
        let token_spans = a.body.token_count;
        let code_lines = a.body.code_lines;
        let store = self.stores.get_mut(&msg.channel).unwrap();
        let idx = store.messages.len();
        store.messages.push(msg.clone());
        store.tokens.push(a.body);
        store.embed_parts.push(a.embed_part);
        store.attachment_parts.push(a.attachment_part);
        store.reaction_rows.push(a.reaction_rows);
        store.counts.push(a.counts);
        store.rows.extend(a.rows);
        store.row_starts.push(store.rows.len() as u32);
        store.by_id.insert(msg.id.clone(), idx);
        store.previews.insert(msg.id.clone(), preview);
        store.handles.insert(msg.id.clone(), handle);
        self.counters.messages_parsed += 1;
        self.counters.rows_computed += rows_added;
        self.retained.messages += 1;
        self.retained.token_spans += token_spans;
        self.retained.code_lines += code_lines;
        self.retained.embeds += embeds_count;
        self.retained.attachment_previews += att_previews;
        self.retained.attachment_preview_lines += att_lines;
        if rkeys > 0 {
            self.retained.reaction_maps += 1;
            self.retained.reaction_entries += rkeys;
        }
        if reply_line.is_some() {
            self.retained.reply_links += 1;
            self.counters.replies_resolved += 1;
        }
        self.retained.row_bytes += rows_for_bytes;
        Ok(())
    }

    pub fn finalize(&mut self) -> CoreResult<Value> {
        if self.ready {
            return Err(CoreError::new(STATE, "host already finalized"));
        }
        self.ready = true;
        let mut total_messages = 0u64;
        let mut total_rows = 0u64;
        let mut per_channel = Vec::new();
        for id in &self.meta.channel_ids {
            let s = self.stores.get(id).unwrap();
            total_messages += s.messages.len() as u64;
            total_rows += s.rows.len() as u64;
            per_channel.push(serde_json::json!({
                "id": id,
                "messages": s.messages.len(),
                "rows": s.rows.len(),
            }));
        }
        Ok(serde_json::json!({
            "channels": self.meta.channel_ids.len(),
            "totalMessages": total_messages,
            "totalRows": total_rows,
            "perChannel": per_channel,
        }))
    }

    pub fn switch_channel(&mut self, channel: &str) -> CoreResult<SwitchResult> {
        let s = self.require_store(channel)?;
        let message_count = s.messages.len();
        let total_rows = s.rows.len() as u32;
        if self.active_id.as_deref() != Some(channel) {
            self.active_id = Some(channel.to_string());
            self.counters.channel_switches += 1;
        }
        Ok(SwitchResult {
            channel: channel.to_string(),
            message_count,
            total_rows,
            index_bytes: 0,
            cold: false,
        })
    }

    pub fn render_viewport_values(
        &mut self,
        channel_v: Option<&Value>,
        scroll_v: Option<&Value>,
        rows_v: Option<&Value>,
        cols_v: Option<&Value>,
    ) -> CoreResult<ViewportResult> {
        let channel = channel_v
            .and_then(|v| v.as_str())
            .ok_or_else(|| CoreError::new(INVALID_CHANNEL, "invalid channel id: undefined"))?;
        {
            let _ = self.require_store(channel)?;
        }
        if !self.ready {
            return Err(CoreError::new(NOT_READY, "host is not finalized"));
        }
        let scroll_i = match scroll_v.and_then(crate::message::value_as_int) {
            Some(v) => v,
            None => {
                return Err(CoreError::new(
                    INVALID_ARGUMENT,
                    "scrollLine must be an integer",
                ))
            }
        };
        let rows_i = match rows_v.and_then(crate::message::value_as_int) {
            Some(v) => v,
            None => {
                return Err(CoreError::new(
                    INVALID_ARGUMENT,
                    "rows must be an integer in 1..200",
                ))
            }
        };
        let cols_i = match cols_v.and_then(crate::message::value_as_int) {
            Some(v) => v,
            None => {
                return Err(CoreError::new(
                    INVALID_ARGUMENT,
                    "cols must be an integer in 8..400",
                ))
            }
        };
        if !(1..=200).contains(&rows_i) {
            return Err(CoreError::new(
                INVALID_ARGUMENT,
                format!("rows must be an integer in 1..200 (got {rows_i})"),
            ));
        }
        if !(8..=400).contains(&cols_i) {
            return Err(CoreError::new(
                INVALID_ARGUMENT,
                format!("cols must be an integer in 8..400 (got {cols_i})"),
            ));
        }
        self.render_viewport(channel, scroll_i, rows_i, cols_i)
    }

    pub fn render_viewport(
        &mut self,
        channel: &str,
        scroll_line: i64,
        rows: i64,
        cols: i64,
    ) -> CoreResult<ViewportResult> {
        {
            let _ = self.require_store(channel)?;
        }
        if !self.ready {
            return Err(CoreError::new(NOT_READY, "host is not finalized"));
        }
        if !(1..=200).contains(&rows) {
            return Err(CoreError::new(
                INVALID_ARGUMENT,
                format!("rows must be an integer in 1..200 (got {rows})"),
            ));
        }
        if !(8..=400).contains(&cols) {
            return Err(CoreError::new(
                INVALID_ARGUMENT,
                format!("cols must be an integer in 8..400 (got {cols})"),
            ));
        }
        if self.active_id.as_deref() != Some(channel) {
            self.active_id = Some(channel.to_string());
            self.counters.channel_switches += 1;
        }
        let store = self.stores.get(channel).unwrap();
        let total_rows = store.rows.len();
        if scroll_line < 0 || scroll_line >= total_rows as i64 {
            return Err(CoreError::new(
                RANGE_SCROLL,
                format!(
                    "scrollLine {scroll_line} outside 0..{}",
                    total_rows as i64 - 1
                ),
            ));
        }
        let end = std::cmp::min(total_rows as i64, scroll_line + rows) - 1;
        let mut texts: Vec<String> = Vec::with_capacity(rows as usize);
        let mut clipped_rows = 0u32;
        let mut max_row_cells = 0u32;
        for line in scroll_line..=end {
            let c = clip_row(&store.rows[line as usize], cols as u32);
            if c.clipped {
                clipped_rows += 1;
            }
            if c.cells > max_row_cells {
                max_row_cells = c.cells;
            }
            texts.push(c.text);
        }
        let rs = &store.row_starts;
        let n = store.messages.len();
        let mut lo = 0usize;
        let mut hi = n;
        while lo < hi {
            let mid = (lo + hi) >> 1;
            if rs[mid + 1] as i64 <= scroll_line {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let first_msg = lo;
        lo = 0;
        hi = n;
        while lo < hi {
            let mid = (lo + hi) >> 1;
            if rs[mid + 1] as i64 <= end {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let last_msg = lo;
        let mut counts = Counts::default();
        if !store.counts.is_empty() {
            let end_i = last_msg.min(n.saturating_sub(1));
            for c in &store.counts[first_msg..=end_i] {
                counts.add(c);
            }
        }
        let text = texts.join("\n");
        let digest = sha256_hex(text.as_bytes());
        let metrics = metrics_json(&MetricsInput {
            channel,
            scroll_line,
            rows: texts.len(),
            cols,
            total_rows: total_rows as u32,
            channel_messages: n,
            clipped_rows,
            max_row_cells,
            text: &text,
            digest: &digest,
            counts,
        });
        self.counters.viewport_calls += 1;
        self.counters.rows_clipped += clipped_rows as u64;
        Ok(ViewportResult {
            channel: channel.to_string(),
            scroll_line,
            cols,
            visible_rows: texts.len(),
            total_rows: total_rows as u32,
            channel_messages: n,
            clipped_rows,
            max_row_cells,
            counts,
            digest,
            text,
            metrics_json: metrics,
        })
    }

    pub fn counters(&self) -> &EagerCounters {
        &self.counters
    }

    pub fn active_channel(&self) -> Option<&str> {
        self.active_id.as_deref()
    }

    pub fn stats_json(&self) -> Value {
        let mut index_entries = 0u64;
        for s in self.stores.values() {
            index_entries += (s.row_starts.len() - 1) as u64;
        }
        serde_json::json!({
            "variant": "baseline",
            "ready": self.ready,
            "activeChannel": self.active_id,
            "wrapWidth": WRAP_WIDTH,
            "replySnippetCells": REPLY_SNIPPET_CELLS,
            "channels": self.meta.channel_ids.len(),
            "retained": {
                "messages": self.retained.messages,
                "bodyTokenArrays": self.retained.messages,
                "tokenSpans": self.retained.token_spans,
                "codeLines": self.retained.code_lines,
                "renderedRows": self.counters.rows_computed,
                "rowBytes": self.retained.row_bytes,
                "embedParts": self.retained.embeds,
                "attachmentPreviews": self.retained.attachment_previews,
                "attachmentPreviewLines": self.retained.attachment_preview_lines,
                "reactionMaps": self.retained.reaction_maps,
                "reactionEntries": self.retained.reaction_entries,
                "replyLinks": self.retained.reply_links,
                "channelIndexEntries": index_entries,
                "channelIndexes": self.stores.len(),
            },
            "counters": {
                "messagesParsed": self.counters.messages_parsed,
                "rowsComputed": self.counters.rows_computed,
                "repliesResolved": self.counters.replies_resolved,
                "viewportCalls": self.counters.viewport_calls,
                "rowsClipped": self.counters.rows_clipped,
                "channelSwitches": self.counters.channel_switches,
                "readAhead": 0,
                "diskReads": 0,
                "diskBytesRead": 0,
                "indexLoads": 0,
                "maxMessagesParsedPerViewport": self.counters.messages_parsed,
            }
        })
    }

    pub fn close(&mut self) {
        self.active_id = None;
    }
}
