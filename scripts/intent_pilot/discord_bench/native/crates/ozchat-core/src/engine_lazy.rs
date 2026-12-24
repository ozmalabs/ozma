//! Optimized lazy host engine: persistent transcripts + byte-offset/row index, lazy record
//! decode (visible + bounded read-ahead), byte-capped LRUs, channel switching.
//! Pure std Rust over the `TranscriptSource` trait (no OS APIs; wasm-compatible via MemSource).
use crate::crc32::crc32;
use crate::error::*;
use crate::hash::sha256_hex;
use crate::index::{build_index, parse_validated, ParsedIndex};
use crate::lru::{ByteLru, CacheCaps, CacheStats};
use crate::manifest::Manifest;
use crate::message::{parse_message_json, Message};
use crate::meta::{valid_channel_id, Meta};
use crate::render::*;
use crate::width::clip_row;
use std::collections::HashMap;
use std::rc::Rc;

/// Abstract byte source for transcripts and index files.
/// Host: mmap-backed files. wasm/tests: in-memory maps (`MemSource`).
pub trait TranscriptSource {
    fn close(&mut self);
    /// Open the channel transcript read-only and return its byte length.
    fn open(&mut self, channel: &str) -> CoreResult<usize>;
    /// Slice of the active transcript (`offset..offset+len`), valid until the next mutable call.
    fn read_active(&mut self, offset: usize, len: usize) -> CoreResult<&[u8]>;
    /// Load raw index file bytes for a channel.
    fn load_index(&mut self, channel: &str) -> CoreResult<Vec<u8>>;
}

/// In-memory source (no OS APIs): used by core tests and available for wasm32 targets.
pub struct MemSource {
    pub transcripts: HashMap<String, Vec<u8>>,
    pub indexes: HashMap<String, Vec<u8>>,
    active: Option<String>,
}

impl MemSource {
    pub fn new() -> Self {
        Self {
            transcripts: HashMap::new(),
            indexes: HashMap::new(),
            active: None,
        }
    }
    pub fn add_channel(&mut self, channel: &str, transcript: Vec<u8>, index: Vec<u8>) {
        self.transcripts.insert(channel.to_string(), transcript);
        self.indexes.insert(channel.to_string(), index);
    }
}

impl Default for MemSource {
    fn default() -> Self {
        Self::new()
    }
}

impl TranscriptSource for MemSource {
    fn close(&mut self) {
        self.active = None;
    }
    fn open(&mut self, channel: &str) -> CoreResult<usize> {
        match self.transcripts.get(channel) {
            Some(t) => {
                self.active = Some(channel.to_string());
                Ok(t.len())
            }
            None => Err(CoreError::new(
                CORRUPT_TRANSCRIPT,
                format!("cannot open transcript for {channel}: missing"),
            )),
        }
    }
    fn read_active(&mut self, offset: usize, len: usize) -> CoreResult<&[u8]> {
        let name = self
            .active
            .clone()
            .ok_or_else(|| CoreError::new(STATE, "no active transcript"))?;
        let t = self
            .transcripts
            .get(&name)
            .ok_or_else(|| CoreError::new(CORRUPT_TRANSCRIPT, "missing transcript"))?;
        t.get(offset..offset + len)
            .ok_or_else(|| CoreError::new(CORRUPT_RECORD, "short read for active transcript"))
    }
    fn load_index(&mut self, channel: &str) -> CoreResult<Vec<u8>> {
        self.indexes.get(channel).cloned().ok_or_else(|| {
            CoreError::new(
                CORRUPT_INDEX,
                format!("cannot read index for {channel}: missing"),
            )
        })
    }
}

pub struct ActiveChannel {
    pub channel: String,
    pub index_bytes: u64,
    pub index: ParsedIndex,
}

#[derive(Clone, Debug, Default)]
pub struct LazyCounters {
    pub parsed_messages: u64,
    pub rows_computed: u64,
    pub viewport_calls: u64,
    pub read_ahead_messages: u64,
    pub max_messages_parsed_per_viewport: u64,
    pub disk_reads: u64,
    pub disk_bytes_read: u64,
    pub index_loads: u64,
    pub channel_switches: u64,
    pub reply_lookups: u64,
}

impl LazyCounters {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "parsedMessages": self.parsed_messages,
            "rowsComputed": self.rows_computed,
            "viewportCalls": self.viewport_calls,
            "readAheadMessages": self.read_ahead_messages,
            "maxMessagesParsedPerViewport": self.max_messages_parsed_per_viewport,
            "diskReads": self.disk_reads,
            "diskBytesRead": self.disk_bytes_read,
            "indexLoads": self.index_loads,
            "channelSwitches": self.channel_switches,
            "replyLookups": self.reply_lookups,
        })
    }
}

pub struct RowEntry {
    pub rows: Vec<String>,
    pub counts: Counts,
}

#[derive(Clone, Debug)]
pub struct ViewportResult {
    pub channel: String,
    pub scroll_line: i64,
    pub cols: i64,
    pub visible_rows: usize,
    pub total_rows: u32,
    pub channel_messages: usize,
    pub clipped_rows: u32,
    pub max_row_cells: u32,
    pub counts: Counts,
    pub digest: String,
    pub text: String,
    pub metrics_json: String,
}

#[derive(Clone, Debug)]
pub struct SwitchResult {
    pub channel: String,
    pub message_count: usize,
    pub total_rows: u32,
    pub index_bytes: u64,
    pub cold: bool,
}

#[derive(Clone, Debug)]
pub struct CacheSnapshot {
    pub messages: CacheStats,
    pub tokens: CacheStats,
    pub rows: CacheStats,
    pub embeds: CacheStats,
    pub replies: CacheStats,
}

impl CacheSnapshot {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "messages": self.messages.to_json(),
            "tokens": self.tokens.to_json(),
            "rows": self.rows.to_json(),
            "embeds": self.embeds.to_json(),
            "replies": self.replies.to_json(),
        })
    }
    pub fn budget_violations(&self) -> u64 {
        self.messages.budget_violations
            + self.tokens.budget_violations
            + self.rows.budget_violations
            + self.embeds.budget_violations
            + self.replies.budget_violations
    }
    pub fn peaks_json(&self) -> serde_json::Value {
        serde_json::json!({
            "messages": {"peakBytes": self.messages.peak_bytes, "peakEntries": self.messages.peak_entries},
            "tokens": {"peakBytes": self.tokens.peak_bytes, "peakEntries": self.tokens.peak_entries},
            "rows": {"peakBytes": self.rows.peak_bytes, "peakEntries": self.rows.peak_entries},
            "embeds": {"peakBytes": self.embeds.peak_bytes, "peakEntries": self.embeds.peak_entries},
            "replies": {"peakBytes": self.replies.peak_bytes, "peakEntries": self.replies.peak_entries},
        })
    }
}

fn body_byte_estimate(body: &Body) -> usize {
    let mut b = 64usize;
    for blk in &body.blocks {
        match blk {
            Block::Text(spans) => {
                for s in spans {
                    b += s.text.len() + 24;
                }
            }
            Block::Code { lang, lines } => {
                b += lang.len() + 32;
                for ln in lines {
                    for s in ln {
                        b += s.text.len() + 24;
                    }
                }
            }
        }
    }
    b
}

fn embed_byte_estimate(part: &Option<EmbedPart>) -> usize {
    let mut b = 24usize;
    if let Some(p) = part {
        for r in &p.rows {
            b += r.len() + 16;
        }
    }
    b
}

fn rows_bytes(rows: &[String]) -> usize {
    let mut b = 48usize;
    for r in rows {
        b += r.len() + 16;
    }
    b
}

pub struct LazyEngine<S: TranscriptSource> {
    pub meta: Meta,
    pub manifest: Manifest,
    pub source: S,
    caps: CacheCaps,
    messages: ByteLru<String, Rc<Message>>,
    tokens: ByteLru<String, Rc<Body>>,
    rows: ByteLru<String, Rc<RowEntry>>,
    embeds: ByteLru<String, Rc<Option<EmbedPart>>>,
    replies: ByteLru<String, Rc<String>>,
    pub active: Option<ActiveChannel>,
    pub counters: LazyCounters,
    read_ahead: usize,
}

impl<S: TranscriptSource> LazyEngine<S> {
    pub fn new(meta: Meta, manifest: Manifest, source: S, caps: CacheCaps) -> Self {
        let read_ahead = manifest.read_ahead as usize;
        Self {
            meta,
            manifest,
            source,
            caps,
            messages: ByteLru::new(
                "messages",
                caps.messages.max_bytes,
                caps.messages.max_entries,
            ),
            tokens: ByteLru::new("tokens", caps.tokens.max_bytes, caps.tokens.max_entries),
            rows: ByteLru::new("rows", caps.rows.max_bytes, caps.rows.max_entries),
            embeds: ByteLru::new("embeds", caps.embeds.max_bytes, caps.embeds.max_entries),
            replies: ByteLru::new("replies", caps.replies.max_bytes, caps.replies.max_entries),
            active: None,
            counters: LazyCounters::default(),
            read_ahead,
        }
    }

    pub fn caps(&self) -> CacheCaps {
        self.caps
    }

    pub fn close(&mut self) {
        self.close_active();
    }

    fn close_active(&mut self) {
        if self.active.is_some() {
            self.source.close();
            self.active = None;
        }
    }

    fn load_channel(&mut self, channel: &str) -> CoreResult<()> {
        let m = self
            .manifest
            .channels
            .get(channel)
            .ok_or_else(|| {
                CoreError::new(
                    CORRUPT_MANIFEST,
                    format!("manifest missing channel {channel}"),
                )
            })?
            .clone();
        self.source.close();
        self.active = None;
        let size = self.source.open(channel)?;
        if size as u64 != m.payload_bytes as u64 {
            self.source.close();
            return Err(CoreError::new(
                CORRUPT_TRANSCRIPT,
                format!(
                    "transcript size {} does not match manifest {} for {}",
                    size, m.payload_bytes, channel
                ),
            ));
        }
        let raw = match self.source.load_index(channel) {
            Ok(r) => r,
            Err(e) => {
                self.source.close();
                return Err(e);
            }
        };
        let parsed = match parse_validated(&raw, &m, channel) {
            Ok(p) => p,
            Err(e) => {
                self.source.close();
                return Err(e);
            }
        };
        self.active = Some(ActiveChannel {
            channel: channel.to_string(),
            index_bytes: m.index_bytes,
            index: parsed,
        });
        Ok(())
    }

    pub fn switch_channel(&mut self, channel: &str) -> CoreResult<SwitchResult> {
        if !valid_channel_id(channel) {
            return Err(CoreError::new(
                INVALID_CHANNEL,
                format!("invalid channel id: {channel}"),
            ));
        }
        if !self.meta.channel_set.contains(channel) {
            return Err(CoreError::new(
                UNKNOWN_CHANNEL,
                format!("unknown channel {channel}"),
            ));
        }
        if let Some(a) = &self.active {
            if a.channel == channel {
                return Ok(SwitchResult {
                    channel: channel.to_string(),
                    message_count: a.index.n,
                    total_rows: a.index.total_rows,
                    index_bytes: a.index_bytes,
                    cold: false,
                });
            }
        }
        self.close_active();
        self.load_channel(channel)?;
        self.counters.index_loads += 1;
        self.counters.channel_switches += 1;
        let a = self.active.as_ref().unwrap();
        Ok(SwitchResult {
            channel: channel.to_string(),
            message_count: a.index.n,
            total_rows: a.index.total_rows,
            index_bytes: a.index_bytes,
            cold: true,
        })
    }

    fn get_message(&mut self, ch: &str, idx: usize) -> CoreResult<Rc<Message>> {
        let key = format!("{ch}\0m\0{idx}");
        if let Some(v) = self.messages.get(&key) {
            return Ok(v.clone());
        }
        let (offset, len, expected_crc, payload_bytes, active_channel) = {
            let a = self
                .active
                .as_ref()
                .ok_or_else(|| CoreError::new(STATE, "channel is not active"))?;
            if a.channel != ch {
                return Err(CoreError::new(STATE, "channel is not active"));
            }
            if idx >= a.index.n {
                return Err(CoreError::new(
                    CORRUPT_RECORD,
                    format!("record {ch}:{idx} out of bounds"),
                ));
            }
            (
                a.index.offsets[idx] as usize,
                a.index.lengths[idx] as usize,
                a.index.crcs[idx],
                a.index.payload_bytes as usize,
                a.channel.clone(),
            )
        };
        if offset + len > payload_bytes {
            return Err(CoreError::new(
                CORRUPT_RECORD,
                format!("record {idx} out of bounds in {ch}"),
            ));
        }
        let parsed: Message = {
            let raw = match self.source.read_active(offset, len) {
                Ok(r) => r,
                Err(e) => {
                    if e.code == IO {
                        return Err(CoreError::new(
                            IO,
                            format!("read failed for {ch}:{idx}: {}", e.message),
                        ));
                    }
                    return Err(CoreError::new(
                        CORRUPT_RECORD,
                        format!("short read for {ch}:{idx}: {}", e.message),
                    ));
                }
            };
            self.counters.disk_reads += 1;
            self.counters.disk_bytes_read += len as u64;
            if raw.len() != len {
                return Err(CoreError::new(
                    CORRUPT_RECORD,
                    format!("short read for {ch}:{idx} ({}/{len})", raw.len()),
                ));
            }
            if crc32(raw) != expected_crc {
                return Err(CoreError::new(
                    CORRUPT_RECORD,
                    format!("checksum mismatch for {ch}:{idx}"),
                ));
            }
            let text = match std::str::from_utf8(raw) {
                Ok(t) => t,
                Err(e) => {
                    return Err(CoreError::new(
                        CORRUPT_RECORD,
                        format!("invalid JSON for {ch}:{idx}: {e}"),
                    ))
                }
            };
            match parse_message_json(text, &self.meta) {
                Ok(m) => m,
                Err(e) => {
                    if e.code == INVALID_MESSAGE && e.message.starts_with("invalid JSON") {
                        return Err(CoreError::new(
                            CORRUPT_RECORD,
                            format!("invalid JSON for {ch}:{idx}: {}", e.message),
                        ));
                    }
                    return Err(CoreError::new(
                        CORRUPT_RECORD,
                        format!("record {ch}:{idx} failed validation: {}", e.message),
                    ));
                }
            }
        };
        if parsed.channel != active_channel {
            return Err(CoreError::new(
                CORRUPT_RECORD,
                format!("record {ch}:{idx} belongs to channel {}", parsed.channel),
            ));
        }
        self.counters.parsed_messages += 1;
        let rc = Rc::new(parsed);
        self.messages.set(key, rc.clone(), len + 48);
        Ok(rc)
    }

    fn get_tokens(&mut self, ch: &str, idx: usize) -> CoreResult<Rc<Body>> {
        let key = format!("{ch}\0t\0{idx}");
        if let Some(v) = self.tokens.get(&key) {
            return Ok(v.clone());
        }
        let msg = self.get_message(ch, idx)?;
        let body = build_body(&msg, &self.meta);
        let bytes = body_byte_estimate(&body) + 64;
        let rc = Rc::new(body);
        self.tokens.set(key, rc.clone(), bytes);
        Ok(rc)
    }

    fn get_embed(&mut self, ch: &str, idx: usize) -> CoreResult<Rc<Option<EmbedPart>>> {
        let key = format!("{ch}\0e\0{idx}");
        if let Some(v) = self.embeds.get(&key) {
            return Ok(v.clone());
        }
        let msg = self.get_message(ch, idx)?;
        let part = compute_embed_part(&msg);
        let bytes = embed_byte_estimate(&part) + 48;
        let rc = Rc::new(part);
        self.embeds.set(key, rc.clone(), bytes);
        Ok(rc)
    }

    fn get_reply_line(&mut self, ch: &str, target_id: &str) -> CoreResult<Rc<String>> {
        let key = format!("{ch}\0r\0{target_id}");
        if let Some(v) = self.replies.get(&key) {
            return Ok(v.clone());
        }
        let target_idx = {
            let a = self
                .active
                .as_ref()
                .ok_or_else(|| CoreError::new(STATE, "channel is not active"))?;
            if a.channel != ch {
                return Err(CoreError::new(STATE, "channel is not active"));
            }
            a.index.find_id(target_id)
        };
        let target_idx = match target_idx {
            Some(i) => i,
            None => {
                return Err(CoreError::new(
                    CORRUPT_RECORD,
                    format!("reply target {target_id} missing from index for {ch}"),
                ))
            }
        };
        self.counters.reply_lookups += 1;
        let tmsg = self.get_message(ch, target_idx)?;
        let tbody = self.get_tokens(ch, target_idx)?;
        let preview = preview_text(&tmsg, &tbody);
        let handle = self
            .meta
            .user_map
            .get(&tmsg.author)
            .map(|u| u.handle.as_str())
            .unwrap_or("unknown");
        let line = reply_line_for(handle, &preview);
        let bytes = line.len() + 32;
        let rc = Rc::new(line);
        self.replies.set(key, rc.clone(), bytes);
        Ok(rc)
    }

    fn get_rows(&mut self, ch: &str, idx: usize) -> CoreResult<Rc<RowEntry>> {
        let key = format!("{ch}\0x\0{idx}");
        if let Some(v) = self.rows.get(&key) {
            return Ok(v.clone());
        }
        let msg = self.get_message(ch, idx)?;
        let body = self.get_tokens(ch, idx)?;
        let embed: Option<Rc<Option<EmbedPart>>> = if msg.embed.is_some() {
            Some(self.get_embed(ch, idx)?)
        } else {
            None
        };
        let attachment_part = compute_attachment_part(&msg);
        let reaction_rows = compute_reaction_part(&msg);
        let reply_line: Option<Rc<String>> = match &msg.reply_to {
            Some(target) => Some(self.get_reply_line(ch, target)?),
            None => None,
        };
        let rows = body_from_parts(
            &body,
            embed.as_deref().and_then(|o| o.as_ref()),
            attachment_part.as_ref(),
            &reaction_rows,
            reply_line.as_deref().map(|s| s.as_str()),
            &msg,
            &self.meta,
        );
        let (rstart, rend) = {
            let a = self
                .active
                .as_ref()
                .ok_or_else(|| CoreError::new(STATE, "channel is not active"))?;
            (a.index.row_start(idx), a.index.row_start(idx + 1))
        };
        let expected = rend - rstart;
        if rows.len() as u32 != expected {
            return Err(CoreError::new(
                CORRUPT_INDEX,
                format!(
                    "row count mismatch for {ch}:{idx}: rendered {}, index says {}",
                    rows.len(),
                    expected
                ),
            ));
        }
        let counts = counts_for(&msg, &body);
        let bytes = rows_bytes(&rows);
        let entry = Rc::new(RowEntry { rows, counts });
        self.rows.set(key, entry.clone(), bytes);
        self.counters.rows_computed += 1;
        Ok(entry)
    }

    pub fn render_viewport(
        &mut self,
        channel: &str,
        scroll_line: i64,
        rows: i64,
        cols: i64,
    ) -> CoreResult<ViewportResult> {
        if !valid_channel_id(channel) {
            return Err(CoreError::new(
                INVALID_CHANNEL,
                format!("invalid channel id: {channel}"),
            ));
        }
        if !self.meta.channel_set.contains(channel) {
            return Err(CoreError::new(
                UNKNOWN_CHANNEL,
                format!("unknown channel {channel}"),
            ));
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
        let need_load = match &self.active {
            Some(a) => a.channel != channel,
            None => true,
        };
        if need_load {
            self.close_active();
            self.load_channel(channel)?;
            self.counters.index_loads += 1;
            self.counters.channel_switches += 1;
        }
        let (total_rows, n) = {
            let a = self.active.as_ref().unwrap();
            (a.index.total_rows, a.index.n)
        };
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
        let (first_idx, last_idx) = {
            let a = self.active.as_ref().unwrap();
            let f = a.index.upper_bound_row_starts(scroll_line as u32) - 1;
            let l = a.index.upper_bound_row_starts(end as u32) - 1;
            (f, l)
        };
        let before_parsed = self.counters.parsed_messages;
        let mut texts: Vec<String> = Vec::with_capacity(rows as usize);
        let mut clipped_rows = 0u32;
        let mut max_row_cells = 0u32;
        let mut counts = Counts::default();
        for i in first_idx..=last_idx {
            let entry = self.get_rows(channel, i)?;
            let (start, stop) = {
                let a = self.active.as_ref().unwrap();
                (
                    a.index.row_start(i) as i64,
                    a.index.row_start(i + 1) as i64 - 1,
                )
            };
            let from = std::cmp::max(scroll_line, start);
            let to = std::cmp::min(end, stop);
            for line in from..=to {
                let row = &entry.rows[(line - start) as usize];
                let c = clip_row(row, cols as u32);
                if c.clipped {
                    clipped_rows += 1;
                }
                if c.cells > max_row_cells {
                    max_row_cells = c.cells;
                }
                texts.push(c.text);
            }
            counts.add(&entry.counts);
        }
        if n > 0 {
            let ahead_limit = std::cmp::min(n - 1, last_idx + self.read_ahead);
            for k in (last_idx + 1)..=ahead_limit {
                self.get_message(channel, k)?;
                self.counters.read_ahead_messages += 1;
            }
        }
        let parsed_this = self.counters.parsed_messages - before_parsed;
        if parsed_this > self.counters.max_messages_parsed_per_viewport {
            self.counters.max_messages_parsed_per_viewport = parsed_this;
        }
        let text = texts.join("\n");
        let digest = sha256_hex(text.as_bytes());
        let metrics = metrics_json(&MetricsInput {
            channel,
            scroll_line,
            rows: texts.len(),
            cols,
            total_rows,
            channel_messages: n,
            clipped_rows,
            max_row_cells,
            text: &text,
            digest: &digest,
            counts,
        });
        self.counters.viewport_calls += 1;
        Ok(ViewportResult {
            channel: channel.to_string(),
            scroll_line,
            cols,
            visible_rows: texts.len(),
            total_rows,
            channel_messages: n,
            clipped_rows,
            max_row_cells,
            counts,
            digest,
            text,
            metrics_json: metrics,
        })
    }

    pub fn cache_snapshot(&self) -> CacheSnapshot {
        CacheSnapshot {
            messages: self.messages.stats(),
            tokens: self.tokens.stats(),
            rows: self.rows.stats(),
            embeds: self.embeds.stats(),
            replies: self.replies.stats(),
        }
    }

    pub fn active_channel(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.channel.as_str())
    }

    pub fn active_index_bytes(&self) -> u64 {
        self.active.as_ref().map(|a| a.index_bytes).unwrap_or(0)
    }
}

/// Helper used by file hosts to build transcript/index bytes for a freshly ingested channel.
#[allow(clippy::too_many_arguments)]
pub fn build_channel_index(
    offsets: &[u32],
    lengths: &[u32],
    row_starts: &[u32],
    crcs: &[u32],
    ids: &[[u8; 8]],
    total_rows: u32,
    payload_bytes: u32,
    transcript_crc32: u32,
) -> (Vec<u8>, u32) {
    build_index(
        offsets,
        lengths,
        row_starts,
        crcs,
        ids,
        total_rows,
        payload_bytes,
        transcript_crc32,
    )
}
