//! Replay renderer for intent-pilot channel snapshots.
//!
//! The renderer reads the ordered snapshot stream produced by the pilot Rust
//! CLI and turns it into human-readable terminal frames. It keeps a small
//! viewport per `(tenant, channel)`: rows are bounded by `--height`, the
//! viewport is anchored to a row when older rows are prepended, edits and
//! removals update that anchor, and all untrusted text is rendered inert.

use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;

pub const DEFAULT_HEIGHT: usize = 8;
pub const MAX_HEIGHT: usize = 1024;
pub const MAX_ROWS_PER_SNAPSHOT: usize = 1024;
pub const MAX_TENANT_BYTES: usize = 128;
pub const MAX_CHANNEL_BYTES: usize = 128;
pub const MAX_CURSOR_BYTES: usize = 128;
pub const MAX_AUTHOR_BYTES: usize = 128;
pub const MAX_TEXT_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: u64,
    pub revision: u64,
    pub author: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub tenant: String,
    pub channel: String,
    pub seq: u64,
    pub rows: Vec<Row>,
    pub next: Option<String>,
}

impl Snapshot {
    pub fn from_json(value: &Value) -> Result<Self, String> {
        let obj = expect_object(value, "snapshot")?;
        reject_unknown_fields(
            obj,
            &["tenant", "channel", "seq", "rows", "next"],
            "snapshot",
        )?;

        let tenant = required_string(obj, "tenant", "snapshot")?;
        if tenant.is_empty() || tenant.len() > MAX_TENANT_BYTES {
            return Err("snapshot: tenant is empty or oversized".into());
        }
        let channel = required_string(obj, "channel", "snapshot")?;
        if channel.is_empty() || channel.len() > MAX_CHANNEL_BYTES {
            return Err("snapshot: channel is empty or oversized".into());
        }
        let seq = required_u64(obj, "seq", "snapshot")?;

        let next = match required(obj, "next", "snapshot")? {
            Value::Null => None,
            Value::String(cursor) => {
                if cursor.len() > MAX_CURSOR_BYTES {
                    return Err("snapshot: next cursor is oversized".into());
                }
                Some(cursor.clone())
            }
            _ => return Err("snapshot: next must be a string or null".into()),
        };

        let raw_rows = required(obj, "rows", "snapshot")?
            .as_array()
            .ok_or_else(|| "snapshot: rows must be an array".to_string())?;
        if raw_rows.len() > MAX_ROWS_PER_SNAPSHOT {
            return Err("snapshot: rows exceeds size limit".into());
        }

        let mut rows = Vec::with_capacity(raw_rows.len());
        let mut seen = HashSet::with_capacity(raw_rows.len());
        for (index, raw) in raw_rows.iter().enumerate() {
            let row = Row::from_json(raw, index)?;
            if !seen.insert(row.id) {
                return Err(format!("snapshot: duplicate row id {}", row.id));
            }
            rows.push(row);
        }

        Ok(Self {
            tenant: tenant.to_owned(),
            channel: channel.to_owned(),
            seq,
            rows,
            next,
        })
    }
}

impl Row {
    fn from_json(value: &Value, index: usize) -> Result<Self, String> {
        let ctx = format!("snapshot.rows[{index}]");
        let obj = expect_object(value, &ctx)?;
        reject_unknown_fields(obj, &["id", "revision", "author", "text"], &ctx)?;

        let id = required_u64(obj, "id", &ctx)?;
        if id == 0 {
            return Err(format!("{ctx}: id must be positive"));
        }
        let revision = required_u64(obj, "revision", &ctx)?;
        if revision == 0 {
            return Err(format!("{ctx}: revision must be positive"));
        }
        let author = required_string(obj, "author", &ctx)?;
        if author.is_empty() || author.len() > MAX_AUTHOR_BYTES {
            return Err(format!("{ctx}: author is empty or oversized"));
        }
        let text = required_string(obj, "text", &ctx)?;
        if text.len() > MAX_TEXT_BYTES {
            return Err(format!("{ctx}: text is oversized"));
        }

        Ok(Self {
            id,
            revision,
            author,
            text,
        })
    }
}

fn expect_object<'a>(value: &'a Value, ctx: &str) -> Result<&'a Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{ctx}: expected an object"))
}

fn reject_unknown_fields(obj: &Map<String, Value>, allowed: &[&str], ctx: &str) -> Result<(), String> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("{ctx}: unknown field `{key}`"));
        }
    }
    Ok(())
}

fn required<'a>(obj: &'a Map<String, Value>, key: &str, ctx: &str) -> Result<&'a Value, String> {
    obj.get(key)
        .ok_or_else(|| format!("{ctx}: missing field `{key}`"))
}

fn required_string(obj: &Map<String, Value>, key: &str, ctx: &str) -> Result<String, String> {
    required(obj, key, ctx)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{ctx}: `{key}` must be a string"))
}

fn required_u64(obj: &Map<String, Value>, key: &str, ctx: &str) -> Result<u64, String> {
    required(obj, key, ctx)?
        .as_u64()
        .ok_or_else(|| format!("{ctx}: `{key}` must be a non-negative integer"))
}

/// Parse a JSON array of snapshots. Nothing is rendered unless every snapshot
/// is valid, so a rejected replay produces no partial output.
pub fn parse_snapshots(input: &str) -> Result<Vec<Snapshot>, String> {
    let value: Value =
        serde_json::from_str(input).map_err(|error| format!("invalid JSON: {error}"))?;
    let array = value
        .as_array()
        .ok_or_else(|| "input must be a JSON array of snapshots".to_string())?;
    let mut snapshots = Vec::with_capacity(array.len());
    for (index, item) in array.iter().enumerate() {
        let snapshot = Snapshot::from_json(item)
            .map_err(|error| format!("snapshot {index}: {error}"))?;
        snapshots.push(snapshot);
    }
    Ok(snapshots)
}

/// Escape untrusted text so a terminal only ever sees inert, single-line text.
///
/// Backslashes are escaped so escape sequences are unambiguous. Newlines,
/// tabs, carriage returns and backslashes get short escapes; all other control,
/// bidi, zero-width and other invisible format characters become `\u{XXXX}`.
/// Ordinary printable Unicode is preserved.
pub fn inert(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if needs_escape(c) => {
                let _ = write!(out, "\\u{{{:04x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn needs_escape(c: char) -> bool {
    let cp = c as u32;
    cp <= 0x1f
        || (0x7f..=0x9f).contains(&cp)
        || matches!(
            cp,
            0x00ad
                | 0x061c
                | 0x070f
                | 0x180e
                | 0x200b..=0x200f
                | 0x2028..=0x202e
                | 0x2060..=0x2064
                | 0x2066..=0x206f
                | 0xfe00..=0xfe0f
                | 0xfeff
                | 0xfff9..=0xfffb
                | 0xe0000..=0xe007f
                | 0xe0100..=0xe01ef
        )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Anchor {
    id: u64,
    /// Screen row (0-based) at which the anchor row was last visible.
    offset: usize,
}

#[derive(Debug, Clone)]
struct ChannelState {
    rows: Vec<Row>,
    top: usize,
    anchor: Option<Anchor>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// 1-based frame number in the replay stream.
    pub index: usize,
    pub tenant: String,
    pub channel: String,
    pub seq: u64,
    pub total_rows: usize,
    /// 0-based index of the first visible row.
    pub top: usize,
    /// 1-based exclusive end index of the visible window.
    pub end: usize,
    pub anchor: Option<u64>,
    pub visible: Vec<Row>,
    pub next: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Renderer {
    height: usize,
    channels: BTreeMap<(String, String), ChannelState>,
    frames: usize,
}

impl Renderer {
    pub fn new(height: usize) -> Result<Self, String> {
        if height == 0 || height > MAX_HEIGHT {
            return Err(format!("height must be between 1 and {MAX_HEIGHT}"));
        }
        Ok(Self {
            height,
            channels: BTreeMap::new(),
            frames: 0,
        })
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// Apply one full snapshot for its channel and return the viewport frame.
    ///
    /// - A channel seen for the first time starts at its newest page (bottom).
    /// - If the channel was at the bottom and the new snapshot only keeps the
    ///   old rows as a prefix (edits and/or appended rows), it stays at the
    ///   bottom so new rows are visible.
    /// - Otherwise the viewport anchors to the remembered row and screen
    ///   offset. This covers prepended older rows, edits, and removals.
    /// - If the anchored row was removed, the nearest surviving row after it
    ///   in the old order becomes the anchor, else the nearest surviving row
    ///   before it.
    /// - The viewport is clamped so it is full whenever enough rows exist and
    ///   never starts past the last full page.
    pub fn push(&mut self, snapshot: &Snapshot) -> Frame {
        let key = (snapshot.tenant.clone(), snapshot.channel.clone());
        let state = self.channels.entry(key).or_insert_with(|| ChannelState {
            rows: Vec::new(),
            top: 0,
            anchor: None,
        });

        let height = self.height;
        let old_rows = std::mem::take(&mut state.rows);
        let old_len = old_rows.len();
        let old_top = state.top;
        let old_anchor = state.anchor;

        let new_rows = &snapshot.rows;
        let len = new_rows.len();
        let was_at_bottom = old_len == 0 || old_top.saturating_add(height) >= old_len;
        let prefix_only = old_len > 0
            && old_len <= len
            && old_rows
                .iter()
                .zip(new_rows.iter())
                .all(|(old, new)| old.id == new.id);

        let (top, anchor) = if len == 0 {
            (0, None)
        } else if was_at_bottom && prefix_only {
            let max_top = len.saturating_sub(height);
            (
                max_top,
                Some(Anchor {
                    id: new_rows[max_top].id,
                    offset: 0,
                }),
            )
        } else {
            let resolved = match old_anchor {
                Some(anchor) if new_rows.iter().any(|row| row.id == anchor.id) => Some(anchor),
                Some(anchor) => fallback_anchor(&old_rows, new_rows, anchor.id),
                None => None,
            };
            match resolved {
                Some(anchor) => {
                    let index = new_rows
                        .iter()
                        .position(|row| row.id == anchor.id)
                        .expect("resolved anchor exists in snapshot");
                    let desired = index.saturating_sub(anchor.offset);
                    let max_top = len.saturating_sub(height);
                    let top = desired.min(max_top);
                    let actual_offset = index - top;
                    let remembered = if actual_offset < height {
                        Anchor {
                            id: anchor.id,
                            offset: actual_offset,
                        }
                    } else {
                        Anchor {
                            id: new_rows[top].id,
                            offset: 0,
                        }
                    };
                    (top, Some(remembered))
                }
                None => {
                    let max_top = len.saturating_sub(height);
                    (
                        max_top,
                        Some(Anchor {
                            id: new_rows[max_top].id,
                            offset: 0,
                        }),
                    )
                }
            }
        };

        let end = top.saturating_add(height).min(len);
        let visible = new_rows[top..end].to_vec();

        state.rows = new_rows.clone();
        state.top = top;
        state.anchor = anchor;

        self.frames += 1;
        Frame {
            index: self.frames,
            tenant: snapshot.tenant.clone(),
            channel: snapshot.channel.clone(),
            seq: snapshot.seq,
            total_rows: len,
            top,
            end,
            anchor: anchor.map(|anchor| anchor.id),
            visible,
            next: snapshot.next.clone(),
        }
    }
}

fn fallback_anchor(old_rows: &[Row], new_rows: &[Row], anchor_id: u64) -> Option<Anchor> {
    let old_index = old_rows.iter().position(|row| row.id == anchor_id)?;
    for row in &old_rows[old_index + 1..] {
        if new_rows.iter().any(|new| new.id == row.id) {
            return Some(Anchor {
                id: row.id,
                offset: 0,
            });
        }
    }
    for row in old_rows[..old_index].iter().rev() {
        if new_rows.iter().any(|new| new.id == row.id) {
            return Some(Anchor {
                id: row.id,
                offset: 0,
            });
        }
    }
    None
}

/// Render one frame as terminal text. The caller supplies the total number of
/// frames so the header can show `frame i/N`.
pub fn render_frame(frame: &Frame, total_frames: usize) -> String {
    let mut out = String::new();
    let range = if frame.total_rows == 0 {
        "visible 0 of 0".to_string()
    } else {
        format!(
            "visible {}-{} of {}",
            frame.top + 1,
            frame.end,
            frame.total_rows
        )
    };
    let anchor = frame
        .anchor
        .map(|id| id.to_string())
        .unwrap_or_else(|| "-".into());
    let next = frame
        .next
        .as_deref()
        .map(inert)
        .unwrap_or_else(|| "-".into());
    let _ = writeln!(
        out,
        "=== frame {}/{} | tenant={} channel={} seq={} | {} | anchor={} | next={}",
        frame.index,
        total_frames,
        inert(&frame.tenant),
        inert(&frame.channel),
        frame.seq,
        range,
        anchor,
        next
    );
    if frame.visible.is_empty() {
        out.push_str("(no rows)\n");
    } else {
        for row in &frame.visible {
            let _ = writeln!(
                out,
                "[{}#{}] {}: {}",
                row.id,
                row.revision,
                inert(&row.author),
                inert(&row.text)
            );
        }
    }
    out
}

/// Replay every snapshot in order and return all rendered frames.
pub fn render_all(snapshots: &[Snapshot], height: usize) -> Result<String, String> {
    let mut renderer = Renderer::new(height)?;
    let frames: Vec<Frame> = snapshots
        .iter()
        .map(|snapshot| renderer.push(snapshot))
        .collect();
    let total = frames.len();
    let mut out = String::new();
    for (index, frame) in frames.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(&render_frame(frame, total));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(id: u64, revision: u64, author: &str, text: &str) -> Row {
        Row {
            id,
            revision,
            author: author.into(),
            text: text.into(),
        }
    }

    fn snap(channel: &str, seq: u64, rows: Vec<Row>, next: Option<&str>) -> Snapshot {
        Snapshot {
            tenant: "demo".into(),
            channel: channel.into(),
            seq,
            rows,
            next: next.map(str::to_owned),
        }
    }

    fn ids(frame: &Frame) -> Vec<u64> {
        frame.visible.iter().map(|row| row.id).collect()
    }

    #[test]
    fn parses_fixture_snapshots() {
        let input = json!([
            {
                "tenant": "demo",
                "channel": "a",
                "seq": 0,
                "rows": [
                    {"id": 3, "revision": 1, "author": "Ada", "text": "a-3"},
                    {"id": 4, "revision": 1, "author": "Ada", "text": "a-4"}
                ],
                "next": "older"
            },
            {
                "tenant": "demo",
                "channel": "b",
                "seq": 0,
                "rows": [],
                "next": null
            }
        ])
        .to_string();
        let snapshots = parse_snapshots(&input).unwrap();
        assert_eq!(snapshots.len(), 2);
        assert_eq!(snapshots[0].channel, "a");
        assert_eq!(snapshots[0].rows[1], row(4, 1, "Ada", "a-4"));
        assert_eq!(snapshots[0].next.as_deref(), Some("older"));
        assert_eq!(snapshots[1].next, None);
    }

    #[test]
    fn rejects_invalid_snapshots() {
        let cases = [
            json!({}),
            json!([{"tenant": "demo", "channel": "a", "seq": 0, "rows": []}]),
            json!([{"tenant": "demo", "channel": "a", "seq": 0, "rows": [], "next": 3}]),
            json!([{"tenant": "demo", "channel": "a", "seq": -1, "rows": [], "next": null}]),
            json!([{"tenant": "demo", "channel": "a", "seq": 0, "rows": [], "next": null, "extra": 1}]),
            json!([{"tenant": "demo", "channel": "a", "seq": 0, "rows": [
                {"id": 1, "revision": 1, "author": "Ada", "text": "x"},
                {"id": 1, "revision": 2, "author": "Ada", "text": "y"}
            ], "next": null}]),
            json!([{"tenant": "demo", "channel": "a", "seq": 0, "rows": [
                {"id": 0, "revision": 1, "author": "Ada", "text": "x"}
            ], "next": null}]),
            json!([{"tenant": "demo", "channel": "a", "seq": 0, "rows": [
                {"id": 1, "revision": 0, "author": "Ada", "text": "x"}
            ], "next": null}]),
            json!([{"tenant": "demo", "channel": "a", "seq": 0, "rows": [
                {"id": 1, "revision": 1, "author": "", "text": "x"}
            ], "next": null}]),
            json!([{"tenant": "demo", "channel": "a", "seq": 0, "rows": [
                {"id": 1, "revision": 1, "author": "Ada", "text": "x", "extra": true}
            ], "next": null}]),
        ];
        for case in cases {
            assert!(parse_snapshots(&case.to_string()).is_err(), "accepted {case}");
        }
        assert!(parse_snapshots("not json").is_err());
    }

    #[test]
    fn rejects_bad_height() {
        assert!(Renderer::new(0).is_err());
        assert!(Renderer::new(MAX_HEIGHT + 1).is_err());
        assert!(Renderer::new(1).is_ok());
        assert!(Renderer::new(MAX_HEIGHT).is_ok());
    }

    #[test]
    fn initial_viewport_is_bounded_to_newest_rows() {
        let rows: Vec<Row> = (1..=5).map(|id| row(id, 1, "Ada", &format!("a-{id}"))).collect();
        let mut renderer = Renderer::new(2).unwrap();
        let frame = renderer.push(&snap("a", 0, rows, None));
        assert_eq!(ids(&frame), vec![4, 5]);
        assert_eq!(frame.top, 3);
        assert_eq!(frame.end, 5);
        assert_eq!(frame.total_rows, 5);
        assert_eq!(frame.anchor, Some(4));
    }

    #[test]
    fn prepend_keeps_anchor_row_visible_and_pinned() {
        let mut renderer = Renderer::new(3).unwrap();
        let first = renderer.push(&snap(
            "a",
            0,
            vec![row(3, 1, "Ada", "a-3"), row(4, 1, "Ada", "a-4")],
            Some("older"),
        ));
        assert_eq!(ids(&first), vec![3, 4]);

        let second = renderer.push(&snap(
            "a",
            0,
            vec![
                row(1, 1, "Ada", "a-1"),
                row(2, 1, "Ada", "a-2"),
                row(3, 1, "Ada", "a-3"),
                row(4, 1, "Ada", "a-4"),
            ],
            None,
        ));
        // Row 3 was the anchor; it remains visible even though older rows were
        // prepended. The full viewport is retained by clamping at the bottom.
        assert_eq!(ids(&second), vec![2, 3, 4]);
        assert_eq!(second.anchor, Some(3));
        assert!(second.visible.iter().any(|row| row.id == 3));

        // A further prepend keeps row 3 anchored at its previous screen row
        // instead of jumping to the newly prepended rows.
        let third = renderer.push(&snap(
            "a",
            0,
            vec![
                row(10, 1, "Ada", "a-10"),
                row(11, 1, "Ada", "a-11"),
                row(1, 1, "Ada", "a-1"),
                row(2, 1, "Ada", "a-2"),
                row(3, 1, "Ada", "a-3"),
                row(4, 1, "Ada", "a-4"),
            ],
            None,
        ));
        assert_eq!(ids(&third), vec![2, 3, 4]);
        assert_eq!(third.anchor, Some(3));
    }

    #[test]
    fn prepend_with_exact_height_keeps_same_rows() {
        let mut renderer = Renderer::new(2).unwrap();
        renderer.push(&snap(
            "a",
            0,
            vec![row(3, 1, "Ada", "a-3"), row(4, 1, "Ada", "a-4")],
            Some("older"),
        ));
        let frame = renderer.push(&snap(
            "a",
            0,
            vec![
                row(1, 1, "Ada", "a-1"),
                row(2, 1, "Ada", "a-2"),
                row(3, 1, "Ada", "a-3"),
                row(4, 1, "Ada", "a-4"),
            ],
            None,
        ));
        assert_eq!(ids(&frame), vec![3, 4]);
        assert_eq!(frame.anchor, Some(3));
        assert_eq!(frame.top, 2);
    }

    #[test]
    fn edit_removal_and_append_update_visible_rows() {
        let mut renderer = Renderer::new(3).unwrap();
        let base = vec![row(1, 1, "Ada", "a-1"), row(2, 1, "Ada", "a-2"), row(3, 1, "Ada", "a-3"), row(4, 1, "Ada", "a-4")];
        renderer.push(&snap("a", 0, base.clone(), None));

        let edited = vec![
            row(1, 1, "Ada", "a-1"),
            row(2, 1, "Ada", "a-2"),
            row(3, 2, "Ada", "a-3-edited"),
            row(5, 1, "Ada", "a-5"),
        ];
        let frame = renderer.push(&snap("a", 3, edited, None));
        assert_eq!(ids(&frame), vec![2, 3, 5]);
        assert!(frame.visible.iter().all(|row| row.id != 4));
        let edited_row = frame.visible.iter().find(|row| row.id == 3).unwrap();
        assert_eq!(edited_row.revision, 2);
        assert_eq!(edited_row.text, "a-3-edited");
    }

    #[test]
    fn append_at_bottom_follows_newest() {
        let mut renderer = Renderer::new(2).unwrap();
        renderer.push(&snap(
            "a",
            0,
            vec![row(3, 1, "Ada", "a-3"), row(4, 1, "Ada", "a-4")],
            None,
        ));
        let frame = renderer.push(&snap(
            "a",
            1,
            vec![
                row(3, 1, "Ada", "a-3"),
                row(4, 1, "Ada", "a-4"),
                row(5, 1, "Ada", "a-5"),
            ],
            None,
        ));
        assert_eq!(ids(&frame), vec![4, 5]);
    }

    #[test]
    fn removed_anchor_falls_back_to_nearest_surviving_row() {
        let mut renderer = Renderer::new(2).unwrap();
        renderer.push(&snap(
            "a",
            0,
            vec![row(3, 1, "Ada", "a-3"), row(4, 1, "Ada", "a-4")],
            None,
        ));
        // Row 3 (the anchor) is removed while older rows are prepended.
        let frame = renderer.push(&snap(
            "a",
            0,
            vec![
                row(1, 1, "Ada", "a-1"),
                row(2, 1, "Ada", "a-2"),
                row(4, 1, "Ada", "a-4"),
            ],
            None,
        ));
        assert!(frame.visible.iter().all(|row| row.id != 3));
        assert_eq!(ids(&frame), vec![2, 4]);
        assert_eq!(frame.anchor, Some(4));

        // Removing the only row leaves an empty frame with no anchor.
        let empty = renderer.push(&snap("a", 0, vec![], None));
        assert!(empty.visible.is_empty());
        assert_eq!(empty.anchor, None);
        assert_eq!(empty.total_rows, 0);
    }

    #[test]
    fn removed_anchor_without_later_survivor_uses_earlier_row() {
        let mut renderer = Renderer::new(2).unwrap();
        renderer.push(&snap(
            "a",
            0,
            vec![row(3, 1, "Ada", "a-3"), row(4, 1, "Ada", "a-4")],
            None,
        ));
        // Row 3 is the anchor and row 4 is gone too; row 2 is the nearest row
        // before the removed anchor.
        let frame = renderer.push(&snap(
            "a",
            0,
            vec![
                row(1, 1, "Ada", "a-1"),
                row(2, 1, "Ada", "a-2"),
                row(5, 1, "Ada", "a-5"),
            ],
            None,
        ));
        assert_eq!(ids(&frame), vec![2, 5]);
        assert_eq!(frame.anchor, Some(2));
    }

    #[test]
    fn channels_keep_independent_scroll_state() {
        let mut renderer = Renderer::new(2).unwrap();
        let a_rows = vec![
            row(1, 1, "Ada", "a-1"),
            row(2, 1, "Ada", "a-2"),
            row(3, 1, "Ada", "a-3"),
            row(4, 1, "Ada", "a-4"),
        ];
        let b_rows = vec![row(3, 1, "Ada", "b-3"), row(4, 1, "Ada", "b-4")];

        let a1 = renderer.push(&snap("a", 0, a_rows.clone(), None));
        let b1 = renderer.push(&snap("b", 0, b_rows.clone(), Some("older")));
        let a2 = renderer.push(&snap("a", 0, a_rows, None));
        let b2 = renderer.push(&snap(
            "b",
            0,
            vec![
                row(1, 1, "Ada", "b-1"),
                row(2, 1, "Ada", "b-2"),
                row(3, 1, "Ada", "b-3"),
                row(4, 1, "Ada", "b-4"),
            ],
            None,
        ));
        let a3 = renderer.push(&snap(
            "a",
            0,
            vec![
                row(1, 1, "Ada", "a-1"),
                row(2, 1, "Ada", "a-2"),
                row(3, 1, "Ada", "a-3"),
                row(4, 1, "Ada", "a-4"),
            ],
            None,
        ));

        assert_eq!(ids(&a1), vec![3, 4]);
        assert_eq!(ids(&b1), vec![3, 4]);
        assert_eq!(ids(&a2), vec![3, 4]);
        assert_eq!(a2.anchor, Some(3));
        assert_eq!(ids(&b2), vec![3, 4]);
        assert_eq!(b2.anchor, Some(3));
        assert_eq!(ids(&a3), vec![3, 4]);
        assert_eq!(a3.anchor, Some(3));
        assert_eq!((a1.channel.as_str(), b1.channel.as_str()), ("a", "b"));
    }

    #[test]
    fn inert_text_neutralizes_controls_and_format_characters() {
        let hostile = "a\nb\tc\\d\u{1b}[31m\u{202e}x\u{0007}\u{009b}\u{200b}y\u{2028}z";
        let escaped = inert(hostile);
        assert_eq!(
            escaped,
            r"a\nb\tc\\d\u{001b}[31m\u{202e}x\u{0007}\u{009b}\u{200b}y\u{2028}z"
        );
        assert!(!escaped.chars().any(|c| c.is_control()));
        assert_eq!(inert("Ada: a-3 ✓"), "Ada: a-3 ✓");
    }

    #[test]
    fn rendered_frame_contains_no_raw_control_characters() {
        let hostile_author = "\u{1b}[31mAda\r\n";
        let hostile_text = "hello\nworld\t!\u{1b}[2J\u{202e}evil\\n\u{009b}31m";
        let frame = Frame {
            index: 1,
            tenant: "de\nmo".into(),
            channel: "a\u{1b}".into(),
            seq: 0,
            total_rows: 1,
            top: 0,
            end: 1,
            anchor: Some(1),
            visible: vec![row(1, 1, hostile_author, hostile_text)],
            next: Some("old\ner".into()),
        };
        let out = render_frame(&frame, 1);
        assert!(!out.chars().any(|c| c.is_control() && c != '\n'));
        assert_eq!(out.lines().count(), 2, "one header plus one row");
        assert!(out.contains(r"\u{001b}[31mAda\r\n"));
        assert!(out.contains(r"hello\nworld\t!\u{001b}[2J\u{202e}evil\\n\u{009b}31m"));
        assert!(out.contains("tenant=de\\nmo channel=a\\u{001b}"));
        assert!(out.contains("next=old\\ner"));
    }

    #[test]
    fn render_all_outputs_every_frame_in_order() {
        let snapshots = vec![
            snap("a", 0, vec![row(3, 1, "Ada", "a-3"), row(4, 1, "Ada", "a-4")], Some("older")),
            snap("b", 0, vec![row(3, 1, "Bob", "b-3")], None),
            snap("a", 0, vec![row(1, 1, "Ada", "a-1"), row(2, 1, "Ada", "a-2"), row(3, 1, "Ada", "a-3"), row(4, 1, "Ada", "a-4")], None),
        ];
        let out = render_all(&snapshots, 2).unwrap();
        let headers: Vec<&str> = out.lines().filter(|line| line.starts_with("=== ")).collect();
        assert_eq!(headers.len(), 3);
        assert!(headers[0].starts_with("=== frame 1/3 | tenant=demo channel=a seq=0 | visible 1-2 of 2 | anchor=3 | next=older"));
        assert!(headers[1].starts_with("=== frame 2/3 | tenant=demo channel=b seq=0 | visible 1-1 of 1 | anchor=3 | next=-"));
        assert!(headers[2].starts_with("=== frame 3/3 | tenant=demo channel=a seq=0 | visible 3-4 of 4 | anchor=3 | next=-"));
        let pos_a2 = out.find("[3#1] Ada: a-3\n[4#1] Ada: a-4").unwrap();
        let pos_b = out.find("[3#1] Bob: b-3").unwrap();
        assert!(pos_a2 < pos_b);
        // Height 2 keeps the anchor rows 3 and 4 visible after the prepend;
        // older rows 1 and 2 stay above the bounded viewport.
        let frame3 = out.split("=== frame 3/3").nth(1).expect("frame 3 present");
        assert!(frame3.contains("[3#1] Ada: a-3\n[4#1] Ada: a-4\n"));
        assert!(!out.contains("[1#1] Ada: a-1"));
        assert!(!out.contains("[2#1] Ada: a-2"));
    }
}
