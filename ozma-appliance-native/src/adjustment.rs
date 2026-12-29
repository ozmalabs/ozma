use super::{Action, Event, Key, Model, Snapshot, Target, Value};
use crate::view::media_art::{decode_png, Image};
use serde_json::json;
use std::sync::Arc;

const TIMER_MINUTES: [u32; 6] = [5, 10, 15, 25, 30, 60];

fn shortcuts(
    rows: Option<&Value>,
    param: &str,
    min: u32,
    max: u32,
    step: u32,
) -> Vec<(u32, String)> {
    if step != 1 {
        return vec![];
    }
    let Some(rows) = rows else {
        return TIMER_MINUTES
            .into_iter()
            .filter(|n| param == "duration" && n * 60 <= max && n * 60 >= min)
            .map(|n| (n * 60, format!("{n} min")))
            .collect();
    };
    let Some(rows) = rows.as_array().filter(|r| r.len() <= 6) else {
        return vec![];
    };
    let mut result: Vec<(u32, String)> = vec![];
    for row in rows {
        let (Some(value), Some(label)) = (number(&row["value"]), row["label"].as_str()) else {
            return vec![];
        };
        if !(min..=max).contains(&value)
            || row.as_object().map(|o| o.len()) != Some(2)
            || label.trim() != label
            || !(1..=12).contains(&label.chars().count())
            || label.chars().any(|c| {
                c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            })
            || result.iter().any(|(v, l)| *v == value || l == label)
        {
            return vec![];
        }
        result.push((value, label.to_owned()));
    }
    result
}

#[derive(Clone)]
pub(crate) struct Thumbnail(pub Arc<Image>);

impl PartialEq for Thumbnail {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(PartialEq)]
pub(crate) struct Scrubber {
    pub expanded: bool,
    pub requested: Option<u32>,
    pub live: u32,
    pub duration: u32,
    pub draft: Option<u32>,
    pub waiting: bool,
    pub chapter: String,
    pub ticks: Vec<u64>,
    pub image: Option<Thumbnail>,
}

#[derive(Clone, PartialEq)]
pub struct Control {
    shortcuts: Vec<(u32, String)>,
    pub(super) id: u32,
    param: String,
    min: u32,
    max: u32,
    step: u32,
    unit: String,
    actual: u32,
    chapters: Vec<(u64, u64, String)>,
    previews: Vec<(u64, u64, String)>,
}

impl Control {
    fn asset_at(&self, position: u32) -> Option<&str> {
        let ms = u64::from(position) * 1000;
        self.previews
            .iter()
            .find(|(start, end, _)| *start <= ms && ms < *end)
            .map(|(_, _, id)| id.as_str())
    }

    pub(super) fn is_seek(&self) -> bool {
        self.param == "seek" && self.unit == "s" && self.min == 0 && self.step == 1
    }

    fn chapter(&self, position: u32) -> &str {
        let ms = u64::from(position) * 1000;
        self.chapters
            .iter()
            .find(|(start, end, _)| *start <= ms && ms < *end)
            .map_or("", |(_, _, title)| title.as_str())
    }

    fn jump(&self, position: u32, forward: bool) -> u32 {
        let starts = self.chapters.iter().filter_map(|(start, end, _)| {
            let second = start.div_ceil(1000);
            (second * 1000 < *end).then_some(second as u32)
        });
        if forward {
            starts.filter(|s| *s > position).min().unwrap_or(position)
        } else {
            let ms = u64::from(position) * 1000;
            let current = self
                .chapters
                .iter()
                .find(|(start, end, _)| *start <= ms && ms < *end)
                .map_or(position, |(start, _, _)| start.div_ceil(1000) as u32);
            starts.filter(|s| *s < current).max().unwrap_or(position)
        }
    }
}

pub(crate) fn timestamp(seconds: u32) -> String {
    format!(
        "{}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

pub(super) struct Edit {
    index: usize,
    id: u32,
    preview: u32,
    waiting: bool,
    observed: u32,
    image: Option<Thumbnail>,
}

// Treat malformed optional media as unavailable, without changing the
// validated action. Ranges are ordered, disjoint and half-open.
fn preview_ranges(value: &Value, max: u32) -> Option<Vec<(u64, u64, String)>> {
    let cues = value.as_array()?;
    if cues.len() > 256 {
        return None;
    }
    let mut ranges = Vec::new();
    let mut previous = 0;
    for cue in cues {
        let start = cue["start_ms"].as_u64()?;
        let end = cue["end_ms"].as_u64()?;
        let asset = cue["asset"].as_str()?;
        if cue.as_object()?.len() != 3
            || start < previous
            || start >= end
            || end > u64::from(max) * 1000
            || asset.len() != 64
            || !asset
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return None;
        }
        ranges.push((start, end, asset.to_owned()));
        previous = end;
    }
    Some(ranges)
}

fn number(v: &Value) -> Option<u32> {
    v.as_u64()?.try_into().ok()
}

// Accept only a single, explicitly typed parameter. Never merge widget params
// or infer the parameter name from presentation metadata alone.
pub(super) fn control(
    s: &Snapshot,
    node: &Value,
    action: &Value,
    id: u32,
    hint: &Value,
) -> Option<Control> {
    let field = hint["field"].as_str()?;
    let param = hint["param"].as_str()?;
    let unit = hint["unit"].as_str()?;
    if hint.as_object()?.len()
        != 6 + usize::from(hint.get("chapters").is_some())
            + usize::from(hint.get("previews").is_some())
        || field.trim().is_empty()
        || param.is_empty()
        || !param
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || unit.chars().count() > 6
        || unit.chars().any(char::is_control)
        || action
            .get("requires_confirmation")
            .is_some_and(|v| v != false)
        || ["params", "action_params", "actionParams"]
            .iter()
            .any(|k| node.get(*k).is_some_and(|v| v != &json!({})))
    {
        return None;
    }
    let actions = s.definition["actions"].as_array()?;
    let key = action["key"].as_str()?;
    if key.trim().is_empty()
        || actions
            .iter()
            .filter(|a| a["id"] == id || a["key"] == key)
            .count()
            != 1
    {
        return None;
    }
    let fields = s.definition["fields"].as_array()?;
    let source = fields.iter().find(|f| f["key"] == field)?;
    let fid = number(&source["id"])?;
    if fid == 0
        || source["type"] != "uint"
        || fields
            .iter()
            .filter(|f| f["key"] == field || f["id"] == fid)
            .count()
            != 1
    {
        return None;
    }

    let min = number(&hint["min"])?;
    let max = number(&hint["max"])?;
    let step = number(&hint["step"])?;
    let actual = number(s.values.get(field)?)?;
    if min >= max || step == 0 || step > max - min || !(min..=max).contains(&actual) {
        return None;
    }
    let schema = &action["params_schema"];
    let decoded;
    let schema = if let Some(raw) = schema.as_str() {
        decoded = serde_json::from_str::<Value>(raw).ok()?;
        &decoded
    } else {
        schema
    };
    let params = if schema["type"] == "object" {
        if schema.as_object()?.keys().any(|k| {
            !matches!(
                k.as_str(),
                "type" | "properties" | "required" | "additionalProperties"
            )
        }) || schema.get("required").is_some_and(|r| r != &json!([param]))
            || schema
                .get("additionalProperties")
                .is_some_and(|v| v != false)
        {
            return None;
        }
        &schema["properties"]
    } else {
        schema
    };
    let declaration = params.get(param)?;
    if params.as_object()?.len() != 1 || param == "type" {
        return None;
    }
    if declaration != "uint" {
        if declaration["type"] != "uint" {
            return None;
        }
        for (name, value) in declaration.as_object()? {
            match name.as_str() {
                "type" => (),
                "minimum" | "min" if number(value)? <= min => (),
                "maximum" | "max" if number(value)? >= max => (),
                _ => return None,
            }
        }
    }
    let mut chapters = Vec::new();
    if let Some(cues) = hint.get("chapters") {
        let cues = cues.as_array()?;
        if param != "seek" || unit != "s" || min != 0 || step != 1 || cues.len() > 64 {
            return None;
        }
        for cue in cues {
            let start = cue["start_ms"].as_u64()?;
            let end = cue["end_ms"].as_u64()?;
            let title = cue["title"].as_str()?.trim();
            if start >= end
                || end > u64::from(max) * 1000
                || title.is_empty()
                || title.chars().any(char::is_control)
            {
                return None;
            }
            chapters.push((start, end, title.chars().take(32).collect()));
        }
    }
    let mut previews = Vec::new();
    if let Some(cues) = hint.get("previews") {
        if param != "seek" || unit != "s" || min != 0 || step != 1 {
            return None;
        }
        if s.definition["meta"]["ozma_ir"]["composition"]["artwork"] != false {
            previews = preview_ranges(cues, max).unwrap_or_default();
        }
    }
    Some(Control {
        shortcuts: shortcuts(
            s.definition["meta"]["ozma_ir"]["composition"]["presets"].get(id.to_string()),
            param,
            min,
            max,
            step,
        ),
        id,
        param: param.into(),
        min,
        max,
        step,
        unit: unit.into(),
        actual,
        chapters,
        previews,
    })
}

impl Model {
    pub(super) fn edit_options(&self) -> &'static [(Key, &'static str)] {
        use Key::*;
        if self.edit.as_ref().is_some_and(|e| e.waiting) {
            return &[(Back, "Dismiss")];
        }
        if self
            .scalar_panel()
            .is_some_and(|p| p.shortcuts[0].is_some())
        {
            return &[
                (Right, "Increase"),
                (Left, "Decrease"),
                (PageUp, "Next preset"),
                (PageDown, "Previous preset"),
                (Back, "Cancel"),
                (Ok, "Apply"),
            ];
        }
        if self
            .control()
            .is_some_and(|c| c.is_seek() && !c.chapters.is_empty())
        {
            return &[
                (Right, "Forward"),
                (Left, "Rewind"),
                (Down, "Next chapter"),
                (Up, "Previous chapter"),
                (Back, "Cancel"),
                (Ok, "Apply"),
            ];
        }
        &[
            (Right, "Increase"),
            (Left, "Decrease"),
            (Back, "Cancel"),
            (Ok, "Apply"),
        ]
    }
    pub(crate) fn scalar_panel(&self) -> Option<ScalarPanel> {
        let Event::Display(s) = &self.event else {
            return None;
        };
        let c = self.control()?;
        if s.definition["meta"]["ozma_ir"]["composition"]["intent_action"] != c.id {
            return None;
        }
        let brightness = match (c.param.as_str(), c.unit.as_str()) {
            ("brightness", "%") if c.max == 100 && c.min == 0 => true,
            ("duration", "s") if c.min == 1 && c.max <= 86400 => false,
            _ => return None,
        };
        let mut shortcuts = [None; 6];
        for (slot, (value, _)) in shortcuts.iter_mut().zip(&c.shortcuts) {
            *slot = Some(*value);
        }
        Some(ScalarPanel {
            shortcuts,
            brightness,
            actual: c.actual,
            draft: self.edit.as_ref().map(|e| e.preview),
            waiting: self.edit.as_ref().is_some_and(|e| e.waiting),
        })
    }
    pub(crate) fn preset_label(&self, value: u32) -> Option<&str> {
        self.control()?
            .shortcuts
            .iter()
            .find(|(v, _)| *v == value)
            .map(|(_, s)| s.as_str())
    }
    pub(crate) fn tap_preset(&mut self, index: usize, x: usize, y: usize) -> bool {
        if self.focus != Some(index) {
            return false;
        }
        let Some(panel) = self.scalar_panel() else {
            return false;
        };
        let a = self.cards[index].area;
        let Some((value, _)) = panel
            .presets(a)
            .find(|(_, r)| (r.x..r.x + r.w).contains(&x) && (r.y..r.y + r.h).contains(&y))
        else {
            return false;
        };
        if panel.waiting || self.blocked_media(self.control().map(|c| c.id)) {
            return true;
        }
        if self.edit.is_none() {
            self.activate(index);
        }
        if let Some(edit) = self.edit.as_mut() {
            edit.preview = value;
        }
        true
    }
    /// Opaque local lookup key for the active draft. Never resolve as a URL or path.
    pub fn seek_preview_asset(&self) -> Option<&str> {
        let edit = self.edit.as_ref()?;
        if edit.waiting || self.focus != Some(edit.index) {
            return None;
        }
        self.control()?.asset_at(edit.preview)
    }

    /// Trusted host supplies the bytes for its own asset key, never definition data.
    #[allow(dead_code)]
    pub fn set_seek_preview_png(&mut self, asset: &str, bytes: &[u8]) -> bool {
        self.install_seek_preview(asset, decode_png(bytes))
    }

    pub(crate) fn install_seek_preview(&mut self, asset: &str, image: Option<Image>) -> bool {
        let matches = self.seek_preview_asset() == Some(asset);
        let Some(edit) = self.edit.as_mut() else {
            return false;
        };
        edit.image = None;
        if matches {
            edit.image = image.map(|im| Thumbnail(Arc::new(im)));
        }
        edit.image.is_some()
    }

    pub(crate) fn scrubber(&self) -> Option<Scrubber> {
        let c = self.control()?;
        if !c.is_seek() {
            return None;
        }
        let draft = self.edit.as_ref().map(|e| e.preview);
        let requested = self
            .notice
            .and_then(|n| n.seek_request)
            .filter(|&(id, pos)| id == c.id && pos <= c.max)
            .map(|(_, pos)| pos);
        Some(Scrubber {
            expanded: self
                .cards
                .iter()
                .all(|card| card.area.y + card.area.h <= 340),
            requested,
            live: c.actual,
            duration: c.max,
            draft,
            waiting: self.edit.as_ref().is_some_and(|e| e.waiting),
            chapter: c
                .chapter(draft.or(requested).unwrap_or(c.actual))
                .to_owned(),
            ticks: c.chapters.iter().map(|v| v.0).collect(),
            image: self.edit.as_ref().and_then(|e| e.image.clone()),
        })
    }
    #[cfg(feature = "network")]
    pub(super) fn submitted_seek(&self) -> Option<(u32, u32)> {
        let edit = self.edit.as_ref()?;
        (edit.waiting && self.control()?.is_seek()).then_some((edit.id, edit.preview))
    }
    pub(super) fn brightness_preview(&self) -> Option<u8> {
        let edit = self.edit.as_ref()?;
        let c = self.control()?;
        (c.param == "brightness"
            && c.unit == "%"
            && c.max <= 100
            && !edit.waiting
            && edit.index == self.focus?
            && edit.id == c.id)
            .then_some(edit.preview as u8)
    }

    fn control(&self) -> Option<&Control> {
        match self.cards.get(self.focus?)?.action.as_ref()? {
            Target::Adjust(c) => Some(c),
            _ => None,
        }
    }

    pub(super) fn begin_edit(&mut self, index: usize, c: &Control) {
        if !self.ambient_home() {
            self.edit = Some(Edit {
                index,
                id: c.id,
                preview: c.actual,
                waiting: false,
                observed: c.actual,
                image: None,
            });
        }
    }

    pub(super) fn refresh_edit(&mut self, same: bool) {
        if let Some(edit) = &self.edit {
            if !same
                || self.focus != Some(edit.index)
                || self
                    .control()
                    .is_none_or(|c| c.id != edit.id || (edit.waiting && c.actual == edit.preview))
            {
                self.edit = None;
            } else if let Some(actual) = self.control().map(|c| c.actual) {
                let edit = self.edit.as_mut().unwrap();
                if edit.observed != actual {
                    edit.observed = actual;
                    edit.image = None;
                }
            }
        }
    }

    pub(super) fn edit_key(&mut self, key: Key) -> Option<Action> {
        let mut edit = self.edit.take()?;
        let c = self.control()?;
        if key == Key::Back || self.focus != Some(edit.index) || edit.id != c.id {
            return None;
        }
        if !edit.waiting {
            let previous = edit.preview;
            let minutes = self.scalar_panel().is_some_and(|p| !p.brightness) && c.step == 1;
            match key {
                Key::PageUp | Key::PageDown if self.scalar_panel().is_some() => {
                    let candidates = c.shortcuts.iter().map(|(v, _)| *v);
                    let target = if key == Key::PageUp {
                        candidates.filter(|&n| n > edit.preview).min()
                    } else {
                        candidates.filter(|&n| n < edit.preview).max()
                    };
                    if let Some(value) = target {
                        edit.preview = value;
                    }
                }
                Key::Up if minutes => edit.preview = edit.preview.saturating_add(60).min(c.max),
                Key::Down if minutes => edit.preview = edit.preview.saturating_sub(60).max(c.min),
                Key::Up | Key::Down if c.is_seek() && !c.chapters.is_empty() => {
                    edit.preview = c.jump(edit.preview, key == Key::Down);
                }
                Key::Right if c.is_seek() => {
                    edit.preview = edit.preview.saturating_add(5).min(c.max)
                }
                Key::Left if c.is_seek() => edit.preview = edit.preview.saturating_sub(5),
                Key::Right | Key::Up => {
                    edit.preview = edit.preview.saturating_add(c.step).min(c.max)
                }
                Key::Left | Key::Down => {
                    edit.preview = edit.preview.saturating_sub(c.step).max(c.min)
                }
                Key::Ok => {
                    if edit.preview == c.actual {
                        return None;
                    }
                    let Event::Display(s) = &self.event else {
                        return None;
                    };
                    let action = Action::Invoke {
                        id: c.id,
                        generation: s.generation,
                        params: json!({(c.param.as_str()): edit.preview}),
                    };
                    edit.waiting = true;
                    edit.image = None;
                    self.edit = Some(edit);
                    return Some(action);
                }
                _ => (),
            }
            if edit.image.is_some() && c.asset_at(previous) != c.asset_at(edit.preview) {
                edit.image = None;
            }
        }
        self.edit = Some(edit);
        None
    }

    pub(crate) fn adjustment_footer(&self) -> Option<String> {
        let c = self.control()?;
        if c.is_seek() {
            let live = timestamp(c.actual);
            return Some(match &self.edit {
                None => format!(
                    "Live {live} / {}   ·   {}   ·   OK to seek",
                    timestamp(c.max),
                    c.chapter(c.actual)
                ),
                Some(e) if e.waiting => format!(
                    "Live {live}   ·   Waiting for {}   ·   Back to dismiss",
                    timestamp(e.preview)
                ),
                Some(e) => format!(
                    "Live {live}   ·   Preview {}   {}   ·   {}OK apply",
                    timestamp(e.preview),
                    c.chapter(e.preview),
                    if c.chapters.is_empty() {
                        ""
                    } else {
                        "Up/Down chapters   ·   "
                    }
                ),
            });
        }
        if self.scalar_panel().is_some_and(|p| !p.brightness) && c.step == 1 {
            let actual = timestamp(c.actual);
            return Some(match &self.edit {
                None => format!("Set duration {actual}   ·   OK to adjust duration"),
                Some(e) if e.waiting => format!("Set duration {actual}   ·   Requested duration {}",timestamp(e.preview)),
                Some(e) => format!("Preview duration {}   ·   Left/Right seconds   ·   Up/Down minutes   ·   OK apply   ·   Back cancel",timestamp(e.preview)),
            });
        }
        let actual = format!("Actual {}{}", c.actual, c.unit);
        Some(match &self.edit {
            None => format!("{actual}     ·     OK to adjust     ·     Arrows to select     ·     Back to exit"),
            Some(e) if e.waiting => format!("{actual}     ·     Waiting for {}{}     ·     Back to dismiss", e.preview, c.unit),
            Some(e) => format!("{actual}     ·     Preview {}{}     ·     Arrows to adjust     ·     OK to apply     ·     Back to cancel", e.preview, c.unit),
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct ScalarPanel {
    shortcuts: [Option<u32>; 6],
    pub brightness: bool,
    pub actual: u32,
    pub draft: Option<u32>,
    pub waiting: bool,
}

impl ScalarPanel {
    pub(crate) fn buttons(self, a: super::Area) -> Option<[super::Area; 2]> {
        if self.draft.is_none() || self.waiting || a.h < 430 || self.presets(a).next().is_none() {
            return None;
        }
        Some(
            [a.x + a.w / 2 - 158, a.x + a.w / 2 + 8].map(|x| super::Area {
                x,
                y: a.y + a.h / 2 + 142,
                w: 150,
                h: 44,
            }),
        )
    }
    pub(crate) fn presets(self, a: super::Area) -> impl Iterator<Item = (u32, super::Area)> {
        let count = if a.h >= 370 && a.w >= 660 {
            self.shortcuts.iter().flatten().count()
        } else {
            0
        };
        let stride = (a.w.saturating_sub(80) / count.max(1)).min(166);
        self.shortcuts
            .into_iter()
            .flatten()
            .take(count)
            .enumerate()
            .map(move |(i, n)| {
                (
                    n,
                    super::Area {
                        x: a.x + a.w / 2 + stride * i + 4 - stride * count / 2,
                        y: a.y + a.h / 2 + 85,
                        w: stride - 8,
                        h: 44,
                    },
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::Canvas;

    fn snapshot() -> Snapshot {
        Snapshot {
            generation: 91,
            values: [("lights.level".into(), json!(47))].into(),
            definition: json!({
                "layout":{"type":"row","start_action_id":73,"children":[
                    {"text":"Lights", "action":"brighten"}]},
                "fields":[{"id":31,"key":"lights.level","type":"uint"}],
                "actions":[{"id":73,"key":"brighten","params_schema":{"brightness":"uint"}}],
                "meta":{"ozma_ir":{"composition":{"mode":"feature","anchor":"focus",
                    "motifs":{"73":"lighting"},"readings":{"73":{"field":"lights.level","kind":"brightness"}},
                    "adjustments":{"73":{"field":"lights.level","param":"brightness","min":0,"max":100,"step":5,"unit":"%"}}
                }}}
            }),
        }
    }

    #[test]
    fn chapter_seek_stays_local_until_ok() {
        let mut s = snapshot();
        s.definition["actions"][0]["params_schema"] = json!({"seek":"uint"});
        s.definition["meta"]["ozma_ir"]["composition"]["adjustments"]["73"] = json!({
            "field":"lights.level","param":"seek","min":0,"max":6000,"step":1,"unit":"s",
            "chapters":[{"start_ms":0,"end_ms":50000,"title":"Opening"},
                        {"start_ms":50001,"end_ms":6000000,"title":"Climb"}]
        });
        let mut m = Model::default();
        m.update(Event::Display(s));
        assert!(m.adjustment_footer().unwrap().contains("Opening"));
        for key in [Key::Ok, Key::Down, Key::Right] {
            assert_eq!(m.key(key), None);
        }
        let footer = m.adjustment_footer().unwrap();
        assert!(
            footer.contains("Live 0:00:47")
                && footer.contains("Preview 0:00:56")
                && footer.contains("Climb")
        );
        assert_eq!(
            m.key(Key::Ok),
            Some(Action::Invoke {
                id: 73,
                generation: 91,
                params: json!({"seek":56})
            })
        );
        assert_eq!(m.key(Key::Ok), None);
    }

    fn movie() -> Snapshot {
        Snapshot {
            generation: 91,
            values: [("position".into(), json!(1240))].into(),
            definition: json!({
                "layout":{"name":"Now playing", "type":"row", "start_action_id":73,
                    "children":[{"text":"Pause","action":"pause"}, {"text":"Seek","action":"seek"}, {"text":"Next","action":"next"}]},
                "fields":[{"id":31,"key":"position","type":"uint"}],
                "actions":[{"id":73,"key":"seek","params_schema":{"seek":"uint"}},
                    {"id":74,"key":"pause"},{"id":75,"key":"next"}],
                "meta":{"ozma_ir":{"composition":{"mode":"feature","anchor":"focus",
                    "motifs":{"73":"cinema"},
                    "adjustments":{"73":{"field":"position","param":"seek","min":0,"max":5400,"step":1,"unit":"s",
                        "chapters":[{"start_ms":0,"end_ms":900000,"title":"Departure"},
                            {"start_ms":900000,"end_ms":2400000,"title":"The crossing"},
                            {"start_ms":2400000,"end_ms":4200000,"title":"Above the clouds"},
                            {"start_ms":4200000,"end_ms":5400000,"title":"Home"}],
                        "previews":[{"start_ms":1245000,"end_ms":1250000,"asset":"a".repeat(64)},
                            {"start_ms":2400000,"end_ms":2410000,"asset":"b".repeat(64)}]
                    }}
                }}}
            }),
        }
    }

    fn fixture(warm: bool) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 320, 180);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut rgb = Vec::new();
        for y in 0i32..180 {
            for x in 0i32..320 {
                let u = if warm { x } else { 319 - x };
                let color = if y > 146 - (u - 220).abs() / 4 {
                    [18, 35, 56]
                } else if y > 68 + (u - 88).abs() / 2 || y > 94 + (u - 175).abs() / 3 {
                    [53, 77, 102]
                } else if (u - 230).pow(2) + (y - 57).pow(2) < 600 {
                    [255, 244, 198]
                } else if warm {
                    [251, 116 + y as u8 / 2, 96]
                } else {
                    [63, 132 + y as u8 / 2, 218]
                };
                rgb.extend(color);
            }
        }
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&rgb)
            .unwrap();
        bytes
    }

    #[test]
    fn timeline_preserves_transport_targets_and_distinguishes_coincident_markers() {
        let mut m = Model::default();
        let mut canvas = Canvas::new();
        let mut s = movie();
        m.update(Event::Display(s.clone()));
        let index = m.focus.unwrap();
        let area = m.cards[index].area;
        assert!(m.scrubber().unwrap().expanded);
        assert!(area.h >= 100 && area.y + area.h < 350);
        m.key(Key::Left);
        assert!(m.scrubber().is_none());
        canvas.draw(&m);
        assert_eq!(
            crate::interact(&mut m, Key::Touch(area.x + area.w / 2, area.y + area.h / 2)),
            None
        );
        assert_eq!(m.focus, Some(index));
        assert_eq!(m.scrubber().unwrap().draft, Some(1240));
        let pixels = canvas.draw(&m);
        let x = 92 + 1096 * 1240 / 5400;
        assert_eq!(pixels[602 * 1280 + x], 0xff60e4ce);
        assert_eq!(pixels[582 * 1280 + x], 0xffffcc72);
        m.key(Key::Down);
        assert_eq!(m.scrubber().unwrap().chapter, "Above the clouds");
        assert_eq!(crate::interact(&mut m, Key::Touch(640, 602)), None);
        assert_eq!(m.scrubber().unwrap().draft, Some(2400));
        assert_eq!(canvas.draw(&m), Canvas::new().draw(&m));
        m.key(Key::Back);
        assert_eq!(m.scrubber().unwrap().chapter, "The crossing");
        s.definition["layout"]["type"] = json!("column");
        s.generation += 1;
        m.update(Event::Display(s));
        assert!(!m.scrubber().unwrap().expanded);
        assert_eq!(canvas.draw(&m), Canvas::new().draw(&m));
    }

    #[test]
    fn seek_image_lifetime_and_damage() {
        let mut m = Model::default();
        let mut s = movie();
        let mut canvas = Canvas::new();
        let id = "a".repeat(64);
        let png = fixture(true);
        m.update(Event::Display(s.clone()));
        let idle = canvas.draw(&m).to_vec();
        assert!(!m.set_seek_preview_png(&id, &png));
        m.key(Key::Ok);
        assert_eq!(m.seek_preview_asset(), None);
        m.key(Key::Right);
        let plain = canvas.draw(&m).to_vec();
        assert_eq!(m.seek_preview_asset(), Some(id.as_str()));
        for (asset, bytes) in [
            ("bad", png.clone()),
            (&id[..], vec![0; 262145]),
            (&id[..], png[..24].to_vec()),
        ] {
            assert!(m.set_seek_preview_png(&id, &png));
            assert!(canvas.draw(&m) != plain);
            assert!(canvas.presented() == Canvas::new().draw(&m));
            assert!(!m.set_seek_preview_png(asset, &bytes));
            assert!(canvas.draw(&m) == plain);
        }
        assert!(m.set_seek_preview_png(&id, &png));
        canvas.draw(&m);
        m.key(Key::Back);
        assert!(canvas.draw(&m) == idle);
        m.key(Key::Ok);
        m.key(Key::Right);
        assert!(m.set_seek_preview_png(&id, &png));
        m.key(Key::Right);
        assert!(m.seek_preview_asset().is_none());
        m.key(Key::Down);
        assert!(m.set_seek_preview_png(&"b".repeat(64), &png));
        m.key(Key::Right);
        assert!(m.scrubber().unwrap().image.is_some());
        m.key(Key::Back);
        m.key(Key::Ok);
        m.key(Key::Right);
        m.key(Key::Right);
        m.key(Key::Left);
        assert!(canvas.draw(&m) == plain);
        assert!(m.set_seek_preview_png(&id, &png));
        s.values.insert("position".into(), json!(1241));
        m.update(Event::Display(s.clone()));
        let state = m.scrubber().unwrap();
        assert!(state.image.is_none());
        assert_eq!((state.live, state.draft), (1241, Some(1245)));
        assert!(m.set_seek_preview_png(&id, &png));
        assert!(m.key(Key::Ok).is_some());
        assert!(m.scrubber().unwrap().image.is_none());
        assert!(!m.set_seek_preview_png(&id, &png));
        m.key(Key::Back);
        m.key(Key::Ok);
        m.key(Key::Right);
        assert!(m.set_seek_preview_png(&id, &png));
        s.generation += 1;
        m.update(Event::Display(s));
        assert!(m.edit.is_none());
    }

    #[test]
    fn seek_ranges_reject_ambiguous_or_external_assets() {
        let s = movie();
        let cues = &s.definition["meta"]["ozma_ir"]["composition"]["adjustments"]["73"]["previews"];
        for asset in [
            "A".repeat(64),
            "a".repeat(65),
            "https://example.invalid".into(),
            "../foo".into(),
        ] {
            let mut bad = cues.clone();
            bad[0]["asset"] = json!(asset);
            assert!(preview_ranges(&bad, 5400).is_none());
        }
        let mut bad = cues.clone();
        bad[1]["start_ms"] = json!(1249999);
        assert!(preview_ranges(&bad, 5400).is_none());
        assert!(preview_ranges(cues, 2400).is_none());
    }

    #[test]
    fn artwork_veto_preserves_scrubbing_without_asset_requests() {
        let mut s = movie();
        s.definition["meta"]["ozma_ir"]["composition"]["artwork"] = json!(false);
        let mut m = Model::default();
        m.update(Event::Display(s));
        m.key(Key::Ok);
        m.key(Key::Right);
        assert!(m.scrubber().is_some());
        assert!(m.seek_preview_asset().is_none());
    }

    #[cfg(feature = "network")]
    fn publication(generation: u64, position: u32) -> Snapshot {
        let mut s = movie();
        s.generation = generation;
        s.values.insert("position".into(), json!(position));
        s.definition["id"] = json!(format!("media-{generation}"));
        let c = &mut s.definition["meta"]["ozma_ir"]["composition"];
        c["media_action"] = json!(73);
        c["observed_after"] = json!(format!("media-{}", generation - 1));
        s
    }

    #[cfg(feature = "network")]
    #[test]
    fn correlated_feedback_never_moves_the_live_marker() {
        use crate::layout::Outcome::*;
        use std::time::Instant;
        let mut m = Model::default();
        let mut canvas = Canvas::new();
        let now = Instant::now();
        for outcome in [Confirmed, Denied, Unknown] {
            m.update(Event::Display(publication(1, 1240)));
            m.key(Key::Ok);
            m.key(Key::Right);
            let action = m.key(Key::Ok).unwrap();
            assert!(m.is_media_request(&action));
            m.media_sent(27, now);
            assert_eq!(m.notice_state(), Some(Pending));
            canvas.draw(&m);
            assert!(!m.media_result(28, outcome, now));
            assert!(m.media_result(27, outcome, now));
            assert!(!m.media_result(27, Confirmed, now));
            assert_eq!(m.scrubber().unwrap().live, 1240);
            assert_eq!(m.scrubber().unwrap().draft, None);
            assert_eq!(m.scrubber().unwrap().requested, Some(1245));
            assert_eq!(canvas.draw(&m), Canvas::new().draw(&m));
            m.key(Key::Ok);
            assert!(m.edit.is_none());
            m.update(Event::Display(publication(2, 1241)));
            assert_eq!(m.scrubber().unwrap().requested, None);
            assert_eq!(
                m.notice_state(),
                match outcome {
                    Confirmed => Some(Confirmed),
                    Unknown => Some(Reconciled),
                    _ => None,
                }
            );
            assert!(!m.media_result(27, Confirmed, now));
            if let Some(end) = m.notice_deadline() {
                assert!(m.expire_notice(end));
            }
            assert_eq!(m.notice_state(), None);
            m.update(Event::Status("Disconnected".into()));
        }
        m.update(Event::Display(publication(1, 1240)));
        m.media_sent(99, now);
        assert!(m.expire_notice(m.notice_deadline().unwrap()));
        assert_eq!(m.notice_state(), Some(Unknown));
        m.update(Event::Display(publication(3, 1242)));
        assert_eq!(m.notice_state(), None);
        m.media_unsent(now);
        m.key(Key::Ok);
        assert!(m.edit.is_some());
    }

    fn paired_scalar(timer: bool) -> Snapshot {
        let mut s = snapshot();
        s.definition["meta"]["ozma_ir"]["interaction"] =
            json!({"mode":"fluid","durations":{"focus":180,"reveal":200,"settle":200,"press":100}});
        s.definition["meta"]["ozma_ir"]["composition"]["intent_action"] = json!(73);
        if timer {
            s.definition["layout"]["children"][0] = json!({"text":"Timer","action":"duration"});
            s.definition["actions"][0] =
                json!({"id":73,"key":"duration","params_schema":{"duration":"uint"}});
            s.definition["fields"] = json!([{"id":31,"key":"timer.duration","type":"uint"},{"id":32,"key":"timer.level","type":"uint"}]);
            let c = &mut s.definition["meta"]["ozma_ir"]["composition"];
            c["motifs"]["73"] = json!("time");
            c["readings"]["73"] = json!({"field":"timer.level","kind":"remaining"});
            c["adjustments"]["73"] = json!({"field":"timer.duration","param":"duration","min":1,"max":86400,"step":1,"unit":"s"});
            s.values = [
                ("timer.duration".into(), json!(300)),
                ("timer.level".into(), json!(35)),
            ]
            .into();
        }
        s
    }

    #[test]
    fn switch_scan_drafts_cancel_and_apply_on_explicit_confirmation() {
        for timer in [false, true] {
            let mut model = Model::default();
            let s = paired_scalar(timer);
            model.update(Event::Display(s.clone()));
            let focus = model.focus;
            for key in [Key::Ok, Key::Next, Key::Ok] {
                assert_eq!(model.key(key), None);
            }
            let draft = model.scalar_panel().unwrap().draft.unwrap();
            assert_ne!(draft, model.scalar_panel().unwrap().actual);
            assert!(model.update(Event::Display(s)));
            assert_eq!(model.scan_label(), Some("Increase"));
            for key in [Key::Previous, Key::Previous, Key::Ok] {
                assert_eq!(model.key(key), None);
            }
            assert_eq!(model.focus, focus);
            assert_eq!(model.scalar_panel().unwrap().draft, None);
            for key in [Key::Ok, Key::Next, Key::Ok, Key::Previous] {
                assert_eq!(model.key(key), None);
            }
            assert_eq!(model.scan_label(), Some("Apply"));
            assert!(matches!(model.key(Key::Ok), Some(Action::Invoke { .. })));
            assert_eq!(model.key(Key::Ok), None);
        }
    }

    #[test]
    fn draft_motion_retargets_without_moving_observations_or_delaying_input() {
        use crate::interaction::Feedback;
        use std::time::{Duration, Instant};
        for timer in [false, true] {
            let mut m = Model::default();
            let s = paired_scalar(timer);
            m.update(Event::Display(s.clone()));
            let mut feedback = Feedback::new(&m.event, false);
            let mut still = Feedback::new(&m.event, true);
            let mut canvas = Canvas::new();
            let start = Instant::now();
            let mid = start + Duration::from_millis(48);
            m.key(Key::Ok);
            for _ in 0..8 {
                m.key(Key::Right);
            }
            let panel = m.scalar_panel().unwrap();
            let target = panel.draft.unwrap();
            assert_eq!(still.draft_geometry(&m, start), None);
            assert_eq!(still.deadline(), None);
            let first = feedback.draft_geometry(&m, start);
            assert_eq!(first, Some(panel.actual as f32));
            canvas.draw_motion(&m, None, 0, first);
            let moving = feedback.draft_geometry(&m, mid);
            assert!(moving.unwrap() > first.unwrap() && moving.unwrap() < target as f32);
            assert!(
                canvas.draw_motion(&m, None, 0, moving)
                    == Canvas::new().draw_motion(&m, None, 0, moving)
            );
            for _ in 0..6 {
                m.key(Key::Left);
            }
            assert_eq!(feedback.draft_geometry(&m, mid), moving);
            let end = feedback.draft_geometry(&m, mid + Duration::from_secs(1));
            assert_eq!(end, Some(m.scalar_panel().unwrap().draft.unwrap() as f32));
            assert_eq!(feedback.deadline(), None);
            assert_eq!(m.event, Event::Display(s));
            m.key(Key::Right);
            let draft = m.scalar_panel().unwrap().draft.unwrap();
            feedback.draft_geometry(&m, mid + Duration::from_secs(2));
            let Some(Action::Invoke { params, .. }) = m.key(Key::Ok) else {
                panic!()
            };
            assert_eq!(params[if timer { "duration" } else { "brightness" }], draft);
            assert_eq!(
                feedback.draft_geometry(&m, mid + Duration::from_secs(2)),
                None
            );
            assert_eq!(feedback.deadline(), None);
        }
    }

    #[test]
    #[ignore = "writes PPM screenshots into OZMA_SEEK_PREVIEW_DIR"]
    fn seek_preview_screenshots() {
        use std::io::Write;
        let dir = std::path::PathBuf::from(std::env::var_os("OZMA_SEEK_PREVIEW_DIR").unwrap());
        assert!(dir.is_dir());
        let mut canvas = Canvas::new();
        let mut m = Model::default();
        m.update(Event::Display(movie()));
        let mut render = |name: &str, m: &Model, geometry: Option<f32>| {
            let mut out = std::io::BufWriter::new(
                std::fs::File::create(dir.join(format!("{name}.ppm"))).unwrap(),
            );
            write!(out, "P6\n1280 720\n255\n").unwrap();
            for pixel in canvas.draw_motion(m, None, 0, geometry) {
                out.write_all(&pixel.to_be_bytes()[1..]).unwrap();
            }
            out.flush().unwrap();
        };
        let mut save = |name: &str, m: &Model| render(name, m, None);
        let load = |name: &str, m: &mut Model| {
            let path = dir.join(format!("{name}.png"));
            let bytes = if path.exists() {
                assert!(path.metadata().unwrap().len() <= 256 * 1024);
                std::fs::read(path).unwrap()
            } else {
                fixture(name == "chapter")
            };
            let id = m.seek_preview_asset().unwrap().to_owned();
            assert!(m.set_seek_preview_png(&id, &bytes), "invalid {name}.png");
        };
        save("live", &m);
        m.key(Key::Ok);
        m.key(Key::Right);
        save("fallback", &m);
        load("preview", &mut m);
        save("preview", &m);
        m.key(Key::Down);
        load("chapter", &mut m);
        save("chapter", &m);
        m.key(Key::Ok);
        #[cfg(feature = "network")]
        m.media_sent(1, std::time::Instant::now());
        save("pending", &m);
        #[cfg(feature = "network")]
        {
            use crate::layout::Outcome::*;
            for (name, outcome) in [
                ("confirmed", Confirmed),
                ("denied", Denied),
                ("unknown", Unknown),
            ] {
                m = Model::default();
                m.update(Event::Display(publication(1, 1240)));
                m.key(Key::Ok);
                m.key(Key::Down);
                let action = m.key(Key::Ok).expect("seek submission");
                assert!(m.is_media_request(&action));
                let now = std::time::Instant::now();
                m.media_sent(2, now);
                assert!(m.media_result(2, outcome, now));
                if outcome == Confirmed {
                    m.update(Event::Display(publication(2, 2400)));
                }
                assert_eq!(
                    m.scrubber().unwrap().live,
                    if outcome == Confirmed { 2400 } else { 1240 }
                );
                save(name, &m);
            }
            m.update(Event::Display(publication(2, 1242)));
            save("reconciled", &m);
            let mut lamp = paired_scalar(false);
            lamp.definition["meta"]["ozma_ir"]["composition"]["adjustments"]["73"]["step"] =
                json!(1);
            lamp.definition["meta"]["ozma_ir"]["composition"]["presets"] = json!({"73":[
                {"label":"Reading","value":80},{"label":"Evening","value":30},{"label":"Night","value":5}]});
            lamp.definition["id"] = json!("intent-light");
            lamp.definition["meta"]["ozma_ir"]["composition"]["intent_action"] = json!(73);
            lamp.values.insert("lights.level".into(), json!(20));
            m.update(Event::Display(lamp.clone()));
            save("light-live", &m);
            m.key(Key::Ok);
            for _ in 0..65 {
                m.key(Key::Right);
            }
            let mut feedback = crate::interaction::Feedback::new(&m.event, false);
            let start = std::time::Instant::now();
            for (name, ms) in [
                ("light-start", 0),
                ("light-moving", 36),
                ("light-preview", 180),
            ] {
                let level =
                    feedback.draft_geometry(&m, start + std::time::Duration::from_millis(ms));
                render(name, &m, level);
            }
            let mut save = |name: &str, m: &Model| render(name, m, None);
            assert!(m.key(Key::Ok).is_some());
            let now = std::time::Instant::now();
            m.media_sent(7, now);
            save("light-pending", &m);
            assert!(m.media_result(7, Confirmed, now));
            lamp.generation += 1;
            lamp.definition["id"] = json!("intent-next");
            lamp.definition["meta"]["ozma_ir"]["composition"]["observed_after"] =
                json!("intent-light");
            lamp.values.insert("lights.level".into(), json!(85));
            m.update(Event::Display(lamp));
            save("light-confirmed", &m);
            let mut timer = paired_scalar(true);
            timer.generation = 120;
            m.update(Event::Display(timer));
            save("timer-live", &m);
            m.key(Key::Ok);
            m.key(Key::Down);
            assert_eq!(m.scalar_panel().unwrap().draft, Some(240));
            for _ in 0..4 {
                m.key(Key::Up);
            }
            for _ in 0..30 {
                m.key(Key::Left);
            }
            assert_eq!(m.scalar_panel().unwrap().draft, Some(450));
            save("timer-preview", &m);
            for _ in 0..3 {
                m.key(Key::PageUp);
            }
            assert_eq!(m.scalar_panel().unwrap().draft, Some(1500));
            save("timer-preset", &m);
            assert!(m.key(Key::Ok).is_some());
            m.media_sent(8, now);
            save("timer-pending", &m);
        }
    }

    #[cfg(feature = "network")]
    #[test]
    fn paired_light_preview_is_local_and_restores_owner_artwork() {
        use crate::layout::{Motif, Outcome};
        use std::time::Instant;
        let mut s = snapshot();
        s.definition["id"] = json!("intent-lamp");
        s.definition["meta"]["ozma_ir"]["composition"]["intent_action"] = json!(73);
        let mut m = Model::default();
        m.update(Event::Display(s.clone()));
        let mut canvas = Canvas::new();
        let live = canvas.draw(&m).to_vec();
        m.key(Key::Ok);
        m.key(Key::Right);
        assert_eq!(m.motif(), Some(Motif::LightingPreview(52)));
        assert_eq!(m.event, Event::Display(s.clone()));
        assert_eq!(canvas.draw(&m), Canvas::new().draw(&m));
        m.key(Key::Back);
        assert_eq!(canvas.draw(&m), live);
        m.key(Key::Ok);
        m.key(Key::Right);
        let action = m.key(Key::Ok).unwrap();
        assert!(m.is_media_request(&action));
        let now = Instant::now();
        m.media_sent(1, now);
        assert_eq!(m.motif(), Some(Motif::Lighting(Some(47))));
        assert_eq!(m.outcome_label(Outcome::Pending), "Waiting for a reading…");
        assert!(m.media_result(1, Outcome::Unknown, now));
        s.definition["meta"]["ozma_ir"]["composition"]["observed_after"] = json!("intent-lamp");
        s.definition["id"] = json!("intent-next");
        s.generation += 1;
        s.values.insert("lights.level".into(), json!(50));
        m.update(Event::Display(s));
        assert_eq!(m.notice_state(), Some(Outcome::Reconciled));
        assert_eq!(m.motif(), Some(Motif::Lighting(Some(50))));
        assert_eq!(canvas.draw(&m), Canvas::new().draw(&m));
    }

    #[test]
    fn authored_order_is_independent_of_numeric_navigation() {
        let mut s = paired_scalar(false);
        s.definition["meta"]["ozma_ir"]["composition"]["adjustments"]["73"]["step"] = json!(1);
        s.definition["meta"]["ozma_ir"]["composition"]["presets"] = json!({"73":[
            {"label":"Reading","value":80},{"label":"Evening","value":30},{"label":"Night","value":5}]});
        let mut m = Model::default();
        m.update(Event::Display(s));
        let area = m.cards[m.focus.unwrap()].area;
        let values: Vec<_> = m
            .scalar_panel()
            .unwrap()
            .presets(area)
            .map(|(v, _)| v)
            .collect();
        assert_eq!(values, [80, 30, 5]);
        m.key(Key::Ok);
        m.key(Key::PageDown);
        assert_eq!(m.scalar_panel().unwrap().draft, Some(30));
        m.key(Key::PageUp);
        assert!(
            matches!(m.key(Key::Ok),Some(Action::Invoke{params,..}) if params==json!({"brightness":80}))
        );
        for bad in [
            json!([]),
            json!([{"label":"x","value":true}]),
            json!([{"label":"x","value":90000}]),
        ] {
            assert!(shortcuts(Some(&bad), "duration", 1, 86400, 1).is_empty());
        }
    }

    #[test]
    fn duration_edit_does_not_reinterpret_remaining_percentage() {
        let mut m = Model::default();
        m.update(Event::Display(paired_scalar(true)));
        assert!(m
            .adjustment_footer()
            .unwrap()
            .contains("Set duration 0:05:00"));
        m.key(Key::Ok);
        m.key(Key::Up);
        assert!(m
            .adjustment_footer()
            .unwrap()
            .contains("Preview duration 0:06:00"));
        assert!(m.key(Key::Ok).is_some());
        assert!(m
            .adjustment_footer()
            .unwrap()
            .contains("Requested duration 0:06:00"));
        assert_eq!(m.scalar_panel().unwrap().actual, 300);
        assert!(matches!(
            m.motif(),
            Some(crate::layout::Motif::Time(Some(35)))
        ));
    }

    #[test]
    fn timer_presets_are_bounded_drafts() {
        let mut m = Model::default();
        let mut s = paired_scalar(true);
        s.definition["meta"]["ozma_ir"]["composition"]["adjustments"]["73"]["max"] = json!(1500);
        m.update(Event::Display(s.clone()));
        let index = m.focus.unwrap();
        let (_, button) = m
            .scalar_panel()
            .unwrap()
            .presets(m.cards[index].area)
            .last()
            .unwrap();
        assert!(crate::interact(&mut m, Key::Touch(button.x + 10, button.y + 10)).is_none());
        assert_eq!(m.scalar_panel().unwrap().draft, Some(1500));
        let [cancel, apply] = m
            .scalar_panel()
            .unwrap()
            .buttons(m.cards[index].area)
            .unwrap();
        assert!(crate::interact(&mut m, Key::Touch(cancel.x + 10, cancel.y + 10)).is_none());
        assert_eq!(m.scalar_panel().unwrap().draft, None);
        m.key(Key::Ok);
        for key in [
            Key::PageDown,
            Key::PageUp,
            Key::PageUp,
            Key::PageUp,
            Key::PageUp,
        ] {
            assert!(m.key(key).is_none());
        }
        assert_eq!(m.scalar_panel().unwrap().draft, Some(1500));
        assert_eq!(m.event, Event::Display(s));
        m.key(Key::Back);
        assert_eq!(m.scalar_panel().unwrap().draft, None);
        m.key(Key::Ok);
        m.key(Key::PageUp);
        assert!(
            matches!(crate::interact(&mut m,Key::Touch(apply.x+10,apply.y+10)),Some(Action::Invoke{params,..}) if params==json!({"duration":600}))
        );
        assert!(m.key(Key::PageDown).is_none());
        assert_eq!(m.scalar_panel().unwrap().draft, Some(600));
    }

    #[test]
    fn preview_cancel_commit_and_readback() {
        let mut s = snapshot();
        let mut m = Model::default();
        m.update(Event::Display(s.clone()));
        let mut canvas = Canvas::new();
        canvas.draw(&m);
        for key in [Key::Ok, Key::Right, Key::Back] {
            assert_eq!(m.key(key), None);
            canvas.draw(&m);
            assert!(canvas.damage().is_some());
            assert!(canvas.presented() == Canvas::new().draw(&m));
        }
        assert!(m.edit.is_none());
        assert_eq!(m.key(Key::Ok), None);
        for _ in 0..25 {
            assert_eq!(m.key(Key::Up), None);
        }
        assert_eq!(m.key(Key::Down), None);
        assert_eq!(m.event, Event::Display(s.clone()));
        assert_eq!(m.motif(), Some(crate::layout::Motif::Lighting(Some(47))));
        s.values.insert("lights.level".into(), json!(50));
        m.update(Event::Display(s.clone()));
        assert!(m.adjustment_footer().unwrap().contains("Preview 95%"));
        assert_eq!(
            m.key(Key::Ok),
            Some(Action::Invoke {
                id: 73,
                generation: 91,
                params: json!({"brightness":95})
            })
        );
        for key in [Key::Ok, Key::Left, Key::Ok] {
            assert_eq!(m.key(key), None);
        }
        assert!(m.adjustment_footer().unwrap().contains("Waiting for 95%"));
        s.values.insert("lights.level".into(), json!(95));
        m.update(Event::Display(s.clone()));
        assert!(m.edit.is_none());
        m.key(Key::Ok);
        m.key(Key::Left);
        s.generation += 1;
        m.update(Event::Display(s));
        assert!(m.edit.is_none());
        assert_eq!(m.key(Key::Ok), None);
    }

    #[test]
    fn encoded_schema_bounds_and_lost_readback() {
        let mut s = snapshot();
        let mut m = Model::default();
        for max in [99, 100] {
            let schema = json!({"type":"object","properties":{"brightness":{"type":"uint","minimum":0,"maximum":max}},"required":["brightness"],"additionalProperties":false});
            s.definition["actions"][0]["params_schema"] = Value::String(schema.to_string());
            m.update(Event::Display(s.clone()));
            assert_eq!(m.focus.is_some(), max == 100);
        }
        m.key(Key::Ok);
        m.key(Key::Left);
        s.values.clear();
        m.update(Event::Display(s));
        assert!(m.edit.is_none());
        assert_eq!(m.key(Key::Ok), None);
    }

    #[test]
    fn malformed_controls_never_fall_back_to_invocation() {
        for (path, value) in [
            ("/actions/0/params_schema", json!({"other":"uint"})),
            ("/actions/0/params_schema/brightness", json!("string")),
            ("/fields/0/type", json!("sint")),
            (
                "/meta/ozma_ir/composition/adjustments/73/param",
                json!("other"),
            ),
            ("/meta/ozma_ir/composition/adjustments/73/step", json!(0)),
            ("/meta/ozma_ir/composition/adjustments/73/max", json!(46)),
            ("/meta/ozma_ir/composition/adjustments", json!({"073":{}})),
            (
                "/layout/children/0",
                json!({"action_id":73,"params":{"other":1}}),
            ),
        ] {
            let mut s = snapshot();
            *s.definition.pointer_mut(path).unwrap() = value;
            let mut m = Model::default();
            m.update(Event::Display(s));
            assert_eq!(m.focus, None, "{path}");
            assert_eq!(m.activate(0), None);
            assert_eq!(m.key(Key::Ok), None);
        }
    }
}
