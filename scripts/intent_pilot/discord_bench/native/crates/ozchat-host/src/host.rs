//! File-backed native host: fresh ingest (validated, framed JSONL transcripts + binary
//! indexes + manifest) and open-mode lazy host (mmap transcripts, LRU caches, switching).
use crate::source::MmapSource;
use ozchat_core::crc32::crc32;
use ozchat_core::engine_lazy::{LazyCounters, LazyEngine, SwitchResult, ViewportResult};
use ozchat_core::error::*;
use ozchat_core::index::{build_index, encode_id};
use ozchat_core::lru::{ByteLru, CacheCap, CacheCaps};
use ozchat_core::manifest::{
    ChannelManifest, Manifest, FORMAT, READ_AHEAD, REPLY_SNIPPET_CELLS, VERSION, WRAP_WIDTH,
};
use ozchat_core::message::{parse_message_json, parse_message_value, value_as_int, Message};
use ozchat_core::meta::{valid_channel_id, Meta};
use ozchat_core::render::{row_count_lean, WRAP_WIDTH as CORE_WRAP};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Fresh,
    Open,
}

impl Mode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Mode::Fresh => "fresh",
            Mode::Open => "open",
        }
    }
}

struct ChannelWriter {
    file: Option<File>,
    pos: u64,
    total_rows: u32,
    offsets: Vec<u32>,
    lengths: Vec<u32>,
    row_starts: Vec<u32>,
    crcs: Vec<u32>,
    ids: Vec<[u8; 8]>,
    id_set: HashSet<[u8; 8]>,
    reply_ids: HashSet<[u8; 8]>,
}

impl ChannelWriter {
    fn new() -> Self {
        Self {
            file: None,
            pos: 0,
            total_rows: 0,
            offsets: Vec::new(),
            lengths: Vec::new(),
            row_starts: vec![0],
            crcs: Vec::new(),
            ids: Vec::new(),
            id_set: HashSet::new(),
            reply_ids: HashSet::new(),
        }
    }
}

pub struct Host {
    pub meta: Meta,
    corpus_dir: PathBuf,
    pub data_dir: PathBuf,
    pub mode: Mode,
    ready: bool,
    manifest: Option<Manifest>,
    writers: Option<HashMap<String, ChannelWriter>>,
    engine: Option<LazyEngine<MmapSource>>,
    caps: CacheCaps,
    fresh_counters: LazyCounters,
}

fn cache_cap_json(c: CacheCap) -> Value {
    json!({"maxBytes": c.max_bytes, "maxEntries": c.max_entries})
}

fn cache_caps_json(caps: &CacheCaps) -> Value {
    json!({
        "messages": cache_cap_json(caps.messages),
        "tokens": cache_cap_json(caps.tokens),
        "rows": cache_cap_json(caps.rows),
        "embeds": cache_cap_json(caps.embeds),
        "replies": cache_cap_json(caps.replies),
    })
}

pub fn load_meta_from_corpus(corpus_dir: &Path) -> CoreResult<Meta> {
    let ch_s = fs::read_to_string(corpus_dir.join("channels.json")).map_err(|e| {
        CoreError::new(
            IO,
            format!(
                "cannot load corpus metadata from {}: {e}",
                corpus_dir.display()
            ),
        )
    })?;
    let us_s = fs::read_to_string(corpus_dir.join("users.json")).map_err(|e| {
        CoreError::new(
            IO,
            format!(
                "cannot load corpus metadata from {}: {e}",
                corpus_dir.display()
            ),
        )
    })?;
    Meta::from_json_str(&ch_s, &us_s)
}

impl Host {
    pub fn create(
        corpus_dir: &Path,
        data_dir: &Path,
        mode: Mode,
        caps: CacheCaps,
    ) -> CoreResult<Host> {
        let corpus_dir = corpus_dir.to_path_buf();
        let data_dir = data_dir.to_path_buf();
        if data_dir.as_os_str().is_empty() {
            return Err(CoreError::new(
                INVALID_ARGUMENT,
                "dataDir is required for optimized host",
            ));
        }
        let abs_data = fs::canonicalize(&data_dir).unwrap_or_else(|_| data_dir.clone());
        let home = std::env::var("HOME").unwrap_or_else(|_| "/nonexistent".to_string());
        if abs_data == Path::new("/") || abs_data == Path::new(&home) {
            return Err(CoreError::new(
                INVALID_ARGUMENT,
                format!("refusing to use {} as dataDir", abs_data.display()),
            ));
        }
        let meta = load_meta_from_corpus(&corpus_dir)?;
        let dirs_t = data_dir.join("t");
        let dirs_i = data_dir.join("i");
        let mut manifest = None;
        let mut engine = None;
        let mut writers = None;
        let mut ready = false;
        match mode {
            Mode::Fresh => {
                let _ = fs::remove_dir_all(&data_dir);
                fs::create_dir_all(&dirs_t)
                    .map_err(|e| CoreError::new(IO, format!("cannot create data dir: {e}")))?;
                fs::create_dir_all(&dirs_i)
                    .map_err(|e| CoreError::new(IO, format!("cannot create index dir: {e}")))?;
                writers = Some(HashMap::new());
            }
            Mode::Open => {
                let raw = fs::read_to_string(data_dir.join("manifest.json")).map_err(|e| {
                    CoreError::new(CORRUPT_MANIFEST, format!("cannot read host manifest: {e}"))
                })?;
                let m = Manifest::from_json_str(&raw, &meta)?;
                let src = MmapSource::new(&data_dir);
                engine = Some(LazyEngine::new(meta.clone(), m.clone(), src, caps));
                manifest = Some(m);
                ready = true;
            }
        }
        Ok(Host {
            meta,
            corpus_dir,
            data_dir,
            mode,
            ready,
            manifest,
            writers,
            engine,
            caps,
            fresh_counters: LazyCounters::default(),
        })
    }

    pub fn corpus_dir(&self) -> &Path {
        &self.corpus_dir
    }
    pub fn ready(&self) -> bool {
        self.ready
    }
    pub fn manifest(&self) -> Option<&Manifest> {
        self.manifest.as_ref()
    }

    fn ensure_writer(&mut self, channel: &str) -> CoreResult<&mut ChannelWriter> {
        let writers = self
            .writers
            .as_mut()
            .ok_or_else(|| CoreError::new(STATE, "host is read-only"))?;
        if !writers.contains_key(channel) {
            let path = self.data_dir.join("t").join(format!("{channel}.log"));
            let file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&path)
                .map_err(|e| CoreError::new(IO, format!("cannot create transcript: {e}")))?;
            writers.insert(channel.to_string(), {
                let mut w = ChannelWriter::new();
                w.file = Some(file);
                w
            });
        }
        Ok(writers.get_mut(channel).unwrap())
    }

    pub fn append_raw_line(&mut self, line: &[u8]) -> CoreResult<()> {
        if self.mode != Mode::Fresh {
            return Err(CoreError::new(STATE, "open-mode host is read-only"));
        }
        if self.ready {
            return Err(CoreError::new(STATE, "host is finalized; cannot append"));
        }
        let text = std::str::from_utf8(line)
            .map_err(|e| CoreError::new(INVALID_MESSAGE, format!("invalid UTF-8: {e}")))?;
        let msg = parse_message_json(text, &self.meta)?;
        self.append_parsed(msg, line)
    }

    pub fn append_value(&mut self, v: &Value) -> CoreResult<()> {
        if self.mode != Mode::Fresh {
            return Err(CoreError::new(STATE, "open-mode host is read-only"));
        }
        if self.ready {
            return Err(CoreError::new(STATE, "host is finalized; cannot append"));
        }
        let msg = parse_message_value(v, &self.meta)?;
        let line = serde_json::to_string(v)
            .map_err(|e| CoreError::new(IO, format!("cannot serialize record: {e}")))?;
        self.append_parsed(msg, line.as_bytes())
    }

    fn append_parsed(&mut self, msg: Message, line: &[u8]) -> CoreResult<()> {
        let meta = &self.meta;
        let row_count = row_count_lean(&msg, meta) as u32;
        {
            let w = self.ensure_writer(&msg.channel)?;
            let id_key = encode_id(&msg.id);
            if w.id_set.contains(&id_key) {
                return Err(CoreError::new(
                    INVALID_MESSAGE,
                    format!("duplicate message id {}", msg.id),
                ));
            }
            if let Some(rt) = &msg.reply_to {
                if !w.id_set.contains(&encode_id(rt)) {
                    return Err(CoreError::new(
                        INVALID_MESSAGE,
                        format!(
                            "reply_to {rt} must reference an earlier message in the same channel"
                        ),
                    ));
                }
            }
            if w.pos + line.len() as u64 + 1 > u32::MAX as u64 {
                return Err(CoreError::new(
                    INVALID_MESSAGE,
                    "transcript exceeds u32 offset space",
                ));
            }
            let new_total = w
                .total_rows
                .checked_add(row_count)
                .ok_or_else(|| CoreError::new(INVALID_MESSAGE, "row index exceeds u32 space"))?;
            let line_crc = crc32(line);
            let mut out = Vec::with_capacity(line.len() + 1);
            out.extend_from_slice(line);
            out.push(b'\n');
            let file = w
                .file
                .as_mut()
                .ok_or_else(|| CoreError::new(IO, "transcript file not open"))?;
            file.write_all(&out)
                .map_err(|e| CoreError::new(IO, format!("short write to transcript: {e}")))?;
            w.offsets.push(w.pos as u32);
            w.lengths.push(line.len() as u32);
            w.crcs.push(line_crc);
            w.ids.push(id_key);
            w.id_set.insert(id_key);
            if msg.reply_to.is_some() {
                w.reply_ids.insert(id_key);
            }
            w.total_rows = new_total;
            w.row_starts.push(new_total);
            w.pos += out.len() as u64;
        }
        Ok(())
    }

    pub fn finalize(&mut self) -> CoreResult<Value> {
        if self.mode != Mode::Fresh {
            return Err(CoreError::new(STATE, "open-mode host cannot finalize"));
        }
        if self.ready {
            return Err(CoreError::new(STATE, "host already finalized"));
        }
        let mut channels_out: HashMap<String, ChannelManifest> = HashMap::new();
        let mut total_messages = 0u64;
        let mut total_rows = 0u64;
        let mut per_channel = Vec::new();
        for id in &self.meta.channel_ids {
            let w = {
                let writers = self.writers.as_mut().unwrap();
                match writers.remove(id) {
                    Some(w) => w,
                    None => {
                        return Err(CoreError::new(
                            STATE,
                            format!("channel {id} was never opened for writing"),
                        ))
                    }
                }
            };
            let t_path = self.data_dir.join("t").join(format!("{id}.log"));
            if let Some(mut f) = w.file {
                f.flush()
                    .map_err(|e| CoreError::new(IO, format!("flush failed: {e}")))?;
                f.sync_all()
                    .map_err(|e| CoreError::new(IO, format!("fsync failed: {e}")))?;
            }
            let payload = fs::read(&t_path).map_err(|e| {
                CoreError::new(IO, format!("cannot read transcript during finalize: {e}"))
            })?;
            if payload.len() as u64 != w.pos {
                return Err(CoreError::new(
                    IO,
                    format!(
                        "transcript size mismatch for {id}: {} vs {}",
                        payload.len(),
                        w.pos
                    ),
                ));
            }
            let transcript_crc = crc32(&payload);
            let n = w.ids.len();
            let total_rows_u32 = w.total_rows;
            let (idx_buf, idx_crc) = build_index(
                &w.offsets,
                &w.lengths,
                &w.row_starts,
                &w.crcs,
                &w.ids,
                total_rows_u32,
                payload.len() as u32,
                transcript_crc,
            );
            let i_path = self.data_dir.join("i").join(format!("{id}.idx"));
            fs::write(&i_path, &idx_buf)
                .map_err(|e| CoreError::new(IO, format!("cannot write index: {e}")))?;
            channels_out.insert(
                id.clone(),
                ChannelManifest {
                    message_count: n as u32,
                    total_rows: total_rows_u32,
                    payload_bytes: payload.len() as u32,
                    transcript_crc32: transcript_crc,
                    index_bytes: idx_buf.len() as u64,
                    index_crc32: idx_crc,
                },
            );
            total_messages += n as u64;
            total_rows += total_rows_u32 as u64;
            per_channel.push(json!({"id": id, "messages": n, "rows": total_rows_u32}));
        }
        let manifest = Manifest {
            format: FORMAT.to_string(),
            version: VERSION,
            wrap_width: CORE_WRAP,
            reply_snippet_cells: REPLY_SNIPPET_CELLS,
            read_ahead: READ_AHEAD as u32,
            channels: channels_out,
            total_messages,
            total_rows,
        };
        let manifest_json = manifest.to_json_string(&self.meta.channel_ids);
        fs::write(self.data_dir.join("manifest.json"), manifest_json)
            .map_err(|e| CoreError::new(IO, format!("cannot write manifest: {e}")))?;
        self.writers = None;
        let src = MmapSource::new(&self.data_dir);
        self.engine = Some(LazyEngine::new(
            self.meta.clone(),
            manifest.clone(),
            src,
            self.caps,
        ));
        self.manifest = Some(manifest);
        self.ready = true;
        Ok(json!({
            "channels": self.meta.channel_ids.len(),
            "totalMessages": total_messages,
            "totalRows": total_rows,
            "perChannel": per_channel,
        }))
    }

    fn require_ready(&self) -> CoreResult<()> {
        if !self.ready {
            return Err(CoreError::new(NOT_READY, "host is not finalized"));
        }
        Ok(())
    }

    fn check_channel_known(&self, channel: &str) -> CoreResult<()> {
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
        Ok(())
    }

    pub fn switch_channel(&mut self, channel: &str) -> CoreResult<SwitchResult> {
        self.check_channel_known(channel)?;
        self.require_ready()?;
        match &mut self.engine {
            Some(e) => e.switch_channel(channel),
            None => Err(CoreError::new(NOT_READY, "host is not finalized")),
        }
    }

    pub fn render_viewport(
        &mut self,
        channel: &str,
        scroll_line: i64,
        rows: i64,
        cols: i64,
    ) -> CoreResult<ViewportResult> {
        self.check_channel_known(channel)?;
        self.require_ready()?;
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
        match &mut self.engine {
            Some(e) => e.render_viewport(channel, scroll_line, rows, cols),
            None => Err(CoreError::new(NOT_READY, "host is not finalized")),
        }
    }

    /// JS-style argument validation for batch/controls where values come from JSON.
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
        self.check_channel_known(channel)?;
        self.require_ready()?;
        let scroll_i = scroll_v.and_then(value_as_int);
        if scroll_i.is_none() {
            return Err(CoreError::new(
                INVALID_ARGUMENT,
                "scrollLine must be an integer",
            ));
        }
        let rows_i = rows_v.and_then(value_as_int);
        if rows_i.is_none() {
            return Err(CoreError::new(
                INVALID_ARGUMENT,
                "rows must be an integer in 1..200",
            ));
        }
        let cols_i = cols_v.and_then(value_as_int);
        if cols_i.is_none() {
            return Err(CoreError::new(
                INVALID_ARGUMENT,
                "cols must be an integer in 8..400",
            ));
        }
        let (scroll_i, rows_i, cols_i) = (scroll_i.unwrap(), rows_i.unwrap(), cols_i.unwrap());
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
        match &mut self.engine {
            Some(e) => e.render_viewport(channel, scroll_i, rows_i, cols_i),
            None => Err(CoreError::new(NOT_READY, "host is not finalized")),
        }
    }

    pub fn verify_channel(&mut self, channel: &str) -> CoreResult<Value> {
        self.check_channel_known(channel)?;
        self.require_ready()?;
        let m = self
            .manifest
            .as_ref()
            .and_then(|m| m.channels.get(channel))
            .cloned()
            .ok_or_else(|| CoreError::new(CORRUPT_MANIFEST, "manifest missing channel"))?;
        let path = self.data_dir.join("t").join(format!("{channel}.log"));
        let payload = fs::read(&path).map_err(|e| {
            CoreError::new(CORRUPT_TRANSCRIPT, format!("cannot read transcript: {e}"))
        })?;
        if payload.len() as u32 != m.payload_bytes {
            return Err(CoreError::new(
                CORRUPT_TRANSCRIPT,
                "transcript size mismatch",
            ));
        }
        let crc = crc32(&payload);
        if crc != m.transcript_crc32 {
            return Err(CoreError::new(
                CORRUPT_TRANSCRIPT,
                "transcript checksum mismatch",
            ));
        }
        Ok(json!({
            "channel": channel,
            "ok": true,
            "payloadBytes": payload.len(),
            "transcriptCrc32": crc,
        }))
    }

    pub fn get_stats(&self) -> Value {
        let (counters, cache_snapshot, active_channel, active_index_bytes) = match &self.engine {
            Some(e) => (
                e.counters.clone(),
                Some(e.cache_snapshot()),
                e.active_channel().map(|s| s.to_string()),
                e.active_index_bytes(),
            ),
            None => (self.fresh_counters.clone(), None, None, 0u64),
        };
        let (caches, cache_peaks) = match &cache_snapshot {
            Some(c) => (c.to_json(), c.peaks_json()),
            None => {
                let empty = |name: &'static str, cap: CacheCap| {
                    ByteLru::<String, ()>::new(name, cap.max_bytes, cap.max_entries)
                        .stats()
                        .to_json()
                };
                (
                    json!({
                        "messages": empty("messages", self.caps.messages),
                        "tokens": empty("tokens", self.caps.tokens),
                        "rows": empty("rows", self.caps.rows),
                        "embeds": empty("embeds", self.caps.embeds),
                        "replies": empty("replies", self.caps.replies),
                    }),
                    json!({
                        "messages": {"peakBytes": 0, "peakEntries": 0},
                        "tokens": {"peakBytes": 0, "peakEntries": 0},
                        "rows": {"peakBytes": 0, "peakEntries": 0},
                        "embeds": {"peakBytes": 0, "peakEntries": 0},
                        "replies": {"peakBytes": 0, "peakEntries": 0},
                    }),
                )
            }
        };
        let disk_channels: Vec<Value> = match &self.manifest {
            Some(m) => self
                .meta
                .channel_ids
                .iter()
                .map(|id| {
                    let c = &m.channels[id];
                    json!({
                        "id": id,
                        "messages": c.message_count,
                        "totalRows": c.total_rows,
                        "transcriptBytes": c.payload_bytes,
                        "indexBytes": c.index_bytes,
                    })
                })
                .collect(),
            None => Vec::new(),
        };
        json!({
            "variant": "optimized",
            "ready": self.ready,
            "mode": self.mode.as_str(),
            "activeChannel": active_channel,
            "wrapWidth": WRAP_WIDTH,
            "replySnippetCells": REPLY_SNIPPET_CELLS,
            "readAhead": READ_AHEAD,
            "channels": self.meta.channel_ids.len(),
            "cacheCaps": cache_caps_json(&self.caps),
            "caches": caches,
            "cachePeaks": cache_peaks,
            "disk": {
                "activeIndexBytes": active_index_bytes,
                "diskReads": counters.disk_reads,
                "diskBytesRead": counters.disk_bytes_read,
                "indexLoads": counters.index_loads,
                "channels": disk_channels,
            },
            "counters": counters.to_json(),
        })
    }

    pub fn close(&mut self) {
        if let Some(e) = &mut self.engine {
            e.close();
        }
    }
}
