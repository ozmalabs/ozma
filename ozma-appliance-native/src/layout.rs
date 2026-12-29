use crate::{Action, Event, Key, Snapshot};
use serde_json::{json, Value};
use std::time::Instant;
#[path = "outcome.rs"]
mod outcome;
pub use outcome::Outcome;
#[path = "widgets/style.rs"]
mod style;
use style::{color, Theme};
#[path = "appearance.rs"]
mod appearance;
pub(crate) use appearance::Panels;
#[path = "adjustment.rs"]
mod adjustment;
#[path = "picker.rs"]
mod picker;
use crate::view::media_art::Feature;
pub(crate) use adjustment::{timestamp, ScalarPanel, Scrubber};
pub(crate) use picker::Picker;

// Keep the wire definition authoritative for field/action IDs. The IR translator
// assigns synthetic IDs when hints are missing, which may differ from the wire.
fn translate(root: &Value) -> Option<Value> {
    let raw = root.get("widget_ir").or_else(|| {
        root.get("widgets").filter(|a| {
            a.get(0)
                .is_some_and(|v| v.get("binding").is_some() && v.get("kind").is_some())
        })
    })?;
    let items = raw
        .as_array()
        .map_or(std::slice::from_ref(raw), Vec::as_slice);
    if items.len() > 64 {
        return Some(Value::Null);
    }
    let mut widgets = Vec::new();
    for item in items {
        let Ok(w) = serde_json::from_value::<ozma_display_ir::WidgetIR>(item.clone()) else {
            return Some(Value::Null);
        };
        if w.validate().is_err() {
            return Some(Value::Null);
        }
        widgets.push(w);
    }
    let mut layout = ozma_display_ir::widget_irs_to_screen_layout(
        root["name"].as_str().unwrap_or("Display"),
        &widgets,
    );
    for (k, v) in root.as_object()? {
        if !matches!(k.as_str(), "widgets" | "widget_ir" | "children") {
            layout[k] = v.clone();
        }
    }
    for (n, w) in layout["widgets"].as_array_mut()?.iter_mut().zip(items) {
        for k in ["style", "typography", "history", "domain"] {
            if let Some(v) = w.get(k) {
                n[k] = v.clone();
            }
        }
        if !w["layout"].is_object() {
            n.as_object_mut()?.remove("w");
        }
        if let Some(a) = w["actions"].get(0) {
            n["action_id"] = a["action_id"].clone();
            if let Some(params) = a.get("params").filter(|v| !v.is_null()) {
                n["params"] = params.clone();
            }
        }
    }
    Some(layout)
}

#[derive(Clone, Copy)]
pub struct Area {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}
pub struct Card {
    pub accessible_name: String,
    pub kind: String,
    pub theme: Theme,
    pub align: String,
    pub vertical: bool,
    pub fill: bool,
    pub image: Option<String>,
    pub points: Vec<(Instant, f64)>,
    pub range: Option<(f64, f64)>,
    metric: Option<String>,
    limit: usize,
    seconds: f64,
    sample: Option<f64>,
    pub area: Area,
    pub label: String,
    pub value: String,
    pub fraction: Option<f64>,
    pub segments: usize,
    pub peak: Option<(f64, Instant)>,
    hold: std::time::Duration,
    pub action: Option<Target>,
}
#[derive(Clone, PartialEq)]
pub enum Target {
    Choices(u32),
    Wire(Action),
    Adjust(adjustment::Control),
    Page(String),
    Back,
}
impl Target {
    fn wire_id(&self) -> Option<u32> {
        match self {
            Self::Choices(id) => Some(*id),
            Self::Wire(Action::Invoke { id, .. }) => Some(*id),
            Self::Adjust(c) => Some(c.id),
            _ => None,
        }
    }
}

const HISTORY_LIMIT: usize = 16;

fn start_page(layout: &Value) -> Option<&str> {
    let pages = layout["pages"].as_object()?;
    let start = layout["start_page"].as_str()?;
    (!start.is_empty() && pages.get(start)?.is_object()).then_some(start)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Motif {
    Hidden,
    Cinema,
    Audio,
    Workspace(Option<u8>),
    Lighting(Option<u8>),
    LightingPreview(u8),
    Play,
    Time(Option<u8>),
}

fn reading(s: &Snapshot, binding: &Value, kind: &str) -> Option<u8> {
    let key = binding["field"].as_str()?;
    if binding.as_object()?.len() != 2 || binding["kind"] != kind || key.trim().is_empty() {
        return None;
    }
    let mut fields = s.definition["fields"]
        .as_array()?
        .iter()
        .filter(|f| f["key"] == key);
    if fields.next()?["type"] != "uint" || fields.next().is_some() {
        return None;
    }
    let value = s.values.get(key)?.as_u64()?;
    (value <= 100).then_some(value as u8)
}

pub struct Model {
    contrast: bool,
    pub(crate) scan: Option<usize>,
    notice: Option<outcome::Notice>,
    pub(crate) picker: Option<Picker>,
    pub(crate) feature_image: Option<Feature>,
    pub(crate) feature: bool,
    pub(crate) panels: Panels,
    pub theme: Theme,
    pub event: Event,
    pub cards: Vec<Card>,
    pub title: String,
    pub focus: Option<usize>,
    edit: Option<adjustment::Edit>,
    page: Option<String>,
    history: std::collections::VecDeque<(String, usize)>,
}
impl Default for Model {
    fn default() -> Self {
        Self {
            contrast: std::env::var("OZMA_HIGH_CONTRAST").as_deref() == Ok("1"),
            scan: None,
            notice: None,
            picker: None,
            feature_image: None,
            feature: false,
            theme: Theme::default(),
            panels: Panels::default(),
            event: Event::Status("Connecting…".into()),
            cards: vec![],
            title: String::new(),
            focus: None,
            edit: None,
            page: None,
            history: Default::default(),
        }
    }
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.chars().take(80).collect(),
        Value::Number(_) | Value::Bool(_) => v.to_string(),
        _ => "—".into(),
    }
}
fn text(v: &Value, s: &Snapshot) -> String {
    let mut result = String::new();
    let mut rest = v.as_str().unwrap_or("");
    while let Some((head, tail)) = rest.split_once('{') {
        let Some((key, next)) = tail.split_once('}') else {
            break;
        };
        result.push_str(head);
        result.push_str(
            &s.values
                .get(key.trim())
                .map(scalar)
                .unwrap_or_else(|| "—".into()),
        );
        rest = next;
        if result.len() > 320 {
            break;
        }
    }
    result.push_str(rest);
    result.chars().take(80).collect()
}
fn bind(n: &Value, s: &Snapshot) -> Option<Target> {
    if n["disabled"] == true || n["enabled"] == false {
        return None;
    }
    if let Some(rule) = n.get("enabled_when") {
        for (key, expected) in rule.as_object()? {
            let actual = s.values.get(key)?;
            if !expected
                .as_array()
                .map_or(expected == actual, |opts| opts.contains(actual))
            {
                return None;
            }
        }
    }
    let layout = &s.definition["layout"];
    if start_page(layout).is_some() {
        if let Some(nav) = n.get("navigate") {
            if n.get("action").is_some() || n.get("action_id").is_some() {
                return None;
            }
            if nav == &json!({"back":true}) {
                return Some(Target::Back);
            }
            let page = nav.as_str()?;
            return (!page.is_empty() && layout["pages"][page].is_object())
                .then(|| Target::Page(page.to_owned()));
        }
    }
    let name = n["action"].as_str();
    let id = n["action_id"].as_u64().or_else(|| n["action"].as_u64());
    let a = s.definition["actions"].as_array()?.iter().find(|a| {
        (name.is_some() || id.is_some())
            && name.is_none_or(|k| a["key"] == k)
            && id.is_none_or(|i| a["id"] == i)
    })?;
    if a["requires_confirmation"] == true {
        return None;
    }
    let id: u32 = a["id"].as_u64()?.try_into().ok()?;
    let composition = &s.definition["meta"]["ozma_ir"]["composition"];
    if let Some(map) = composition.get("choices") {
        let entries = map.as_object()?;
        if entries.keys().any(|k| {
            k.parse::<u32>()
                .map_or(true, |v| v == 0 || v.to_string() != *k)
        }) {
            return None;
        }
        if let Some(project) = entries.get(&id.to_string()) {
            if composition["adjustments"].get(id.to_string()).is_some() {
                return None;
            }
            return picker::bind(s, n, a, id, project);
        }
    }
    if picker::declares_choices(&a["params_schema"]) {
        return None;
    }
    if let Some(map) = s.definition["meta"]["ozma_ir"]["composition"].get("adjustments") {
        let entries = map.as_object()?;
        if entries.keys().any(|k| {
            k.parse::<u32>()
                .map_or(true, |v| v == 0 || v.to_string() != *k)
        }) {
            return None;
        }
        if let Some(hint) = entries.get(&id.to_string()) {
            return adjustment::control(s, n, a, id, hint).map(Target::Adjust);
        }
    }
    let mut params = n
        .get("params")
        .or_else(|| n.get("action_params"))
        .or_else(|| n.get("actionParams"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    for v in params.as_object_mut()?.values_mut() {
        if let Some(k) = v
            .as_str()
            .and_then(|t| t.strip_prefix('{'))
            .and_then(|t| t.strip_suffix('}'))
        {
            *v = s.values.get(k)?.clone();
        }
    }
    Some(Target::Wire(Action::Invoke {
        id,
        generation: s.generation,
        params,
    }))
}

fn layout(n: &Value, s: &Snapshot, b: Area, out: &mut Vec<Card>, depth: u8, inherited: Theme) {
    if depth > 12 || out.len() >= 64 || b.w < 40 || b.h < 16 || !n.is_object() {
        return;
    }
    let kind = n["type"].as_str().unwrap_or("text");
    let mut theme = inherited.styled(n, s);
    if let Some(nodes) = n
        .get("children")
        .or_else(|| n.get("widgets"))
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        let count = nodes.len().min(64);
        let cols = match kind {
            "row" => count,
            "column" => 1,
            _ => n["columns"]
                .as_u64()
                .unwrap_or(count.min(3) as u64)
                .clamp(1, 64) as usize,
        };
        let rows = count.div_ceil(cols);
        for (i, child) in nodes.iter().take(count).enumerate() {
            let mut cell = Area {
                x: b.x + i % cols * (b.w / cols),
                y: b.y + i / cols * (b.h / rows),
                w: b.w / cols,
                h: b.h / rows,
            };
            if let (Some(width), Some(height), Some(w), Some(h)) = (
                n["width"].as_f64(),
                n["height"].as_f64(),
                child["w"].as_f64(),
                child["h"].as_f64(),
            ) {
                let x = child["x"].as_f64().unwrap_or(0.);
                let y = child["y"].as_f64().unwrap_or(0.);
                if width <= 0.
                    || height <= 0.
                    || w <= 0.
                    || h <= 0.
                    || x < 0.
                    || y < 0.
                    || x + w > width
                    || y + h > height
                {
                    continue;
                }
                cell = Area {
                    x: b.x + (x / width * b.w as f64) as usize,
                    y: b.y + (y / height * b.h as f64) as usize,
                    w: (w / width * b.w as f64) as usize,
                    h: (h / height * b.h as f64) as usize,
                };
            }
            layout(child, s, cell, out, depth + 1, theme);
        }
        return;
    }
    let field = s.definition["fields"].as_array().and_then(|fs| {
        fs.iter().find(|f| {
            if n["metric"].as_str().is_some_and(|m| !m.is_empty()) {
                n["metric"] == f["key"]
            } else {
                n["field"] == f["id"] || n["field"] == f["key"]
            }
        })
    });
    let key = field.and_then(|f| f["key"].as_str());
    let v = key.and_then(|k| s.values.get(k));
    let label = text(
        n.get("label")
            .or_else(|| n.get("title"))
            .unwrap_or(&n["accessibility_label"]),
        s,
    );
    let sample = v.and_then(Value::as_f64);
    let decimals = n["decimals"].as_u64().or_else(|| {
        n["format"]
            .as_str()?
            .strip_prefix('.')?
            .strip_suffix('f')?
            .parse()
            .ok()
    });
    let mut value = if n["text"].is_string() {
        text(&n["text"], s)
    } else if let (Some(x), Some(d)) = (sample, decimals) {
        format!("{:.*}", d.min(6) as usize, x)
    } else if key.is_some() {
        v.map(scalar).unwrap_or_else(|| "—".into())
    } else {
        String::new()
    };
    if v.is_some() {
        if let Some(unit) = n["unit"].as_str().or_else(|| field?["unit"].as_str()) {
            value.push_str(&unit.chars().take(12).collect::<String>());
        }
    }
    let min = n["min"].as_f64().unwrap_or(0.);
    let max = n["max"].as_f64().unwrap_or(100.);
    let valid = max > min && (max - min).is_finite();
    let fraction = if matches!(kind, "bar" | "progress" | "gauge" | "vu_meter") && valid {
        v.and_then(Value::as_f64)
            .map(|v| ((v - min) / (max - min)).clamp(0., 1.))
    } else {
        None
    };
    let action = bind(n, s);
    let custom = color(&n["color"], s).or_else(|| color(&n["style"]["tokens"]["color"], s));
    theme.panel = color(&n["background"], s)
        .or_else(|| color(&n["style"]["tokens"]["background"], s))
        .unwrap_or(theme.panel);
    theme.accent = custom.unwrap_or(theme.accent);
    if let Some(x) = sample {
        if !n["domain"]["thresholds"].is_array() {
            for (key, at) in [("warn", 0.75), ("crit", 0.9)] {
                if x >= n[key].as_f64().unwrap_or(min + (max - min) * at) {
                    theme.accent = color(&n[format!("{key}_color")], s).unwrap_or(theme.accent);
                }
            }
        }
        if let Some(t) = n["domain"]["thresholds"].as_array().and_then(|a| {
            a.iter()
                .filter(|t| t["at"].as_f64().is_some_and(|at| x >= at))
                .max_by(|a, b| a["at"].as_f64().partial_cmp(&b["at"].as_f64()).unwrap())
        }) {
            theme.accent = color(&t["color"], s).unwrap_or(theme.accent);
        }
    }
    if (custom.is_some() || theme.accent != inherited.accent) && fraction.is_none() {
        theme.foreground = theme.accent;
    }
    let image = ["icon_asset", "asset_id", "asset", "url"]
        .iter()
        .find_map(|&k| n[k].as_str())
        .filter(|v| v.len() <= 128)
        .map(str::to_owned);
    let label = if label.is_empty() && value.is_empty() {
        n["action"]
            .as_str()
            .unwrap_or(if kind == "image" || image.is_some() {
                "Image unavailable"
            } else {
                "Unsupported widget"
            })
            .to_owned()
    } else {
        label
    };
    out.push(Card {
        accessible_name: if ["private", "sensitive", "hidden", "secret"]
            .iter()
            .any(|k| n[*k] == true)
            || n.get("privacy").is_some()
        {
            String::new()
        } else {
            ["accessibility_label", "label", "title"]
                .iter()
                .filter_map(|k| n[*k].as_str())
                .find(|s| !s.trim().is_empty() && !s.contains(['{', '}', '/', '\\', '@', ':']))
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect()
        },
        segments: n["segments"].as_u64().unwrap_or(20).clamp(1, 100) as usize,
        hold: std::time::Duration::from_millis(
            n["peak_hold_ms"].as_u64().unwrap_or(1000).min(10000),
        ),
        peak: None,
        kind: kind.to_owned(),
        theme,
        align: n["align"].as_str().unwrap_or("center").into(),
        vertical: n["orientation"] == "vertical",
        fill: n["fill"] == true,
        image,
        range: (valid && (n["min"].is_number() || n["max"].is_number())).then_some((min, max)),
        metric: key.map(str::to_owned),
        sample,
        limit: n["history"]["retention_points"]
            .as_u64()
            .unwrap_or(240)
            .clamp(1, 512) as usize,
        seconds: n["history_seconds"]
            .as_f64()
            .or_else(|| n["history"]["window_seconds"].as_f64())
            .unwrap_or(60.)
            .clamp(0.01, 86400.),
        points: n["samples"]
            .as_array()
            .map(|a| {
                a.iter()
                    .rev()
                    .take(511)
                    .rev()
                    .filter_map(Value::as_f64)
                    .map(|v| (Instant::now(), v))
                    .collect()
            })
            .unwrap_or_default(),
        area: b,
        label,
        value,
        fraction,
        action,
    });
}

impl Model {
    pub(crate) fn focused_media(&self) -> Option<&Value> {
        if !self.feature {
            return None;
        }
        let Event::Display(s) = &self.event else {
            return None;
        };
        let id = self.cards.get(self.focus?)?.action.as_ref()?.wire_id()?;
        s.definition["meta"]["ozma_ir"]["composition"]["media"].get(id.to_string())
    }

    // Focus can change without rebuilding the cards. Resolve against the
    // validated target so named actions and numeric bindings behave alike.
    pub(crate) fn motif(&self) -> Option<Motif> {
        if !self.feature {
            return None;
        }
        let Event::Display(s) = &self.event else {
            return None;
        };
        if s.definition["meta"]["ozma_ir"]["composition"]["artwork"] == false {
            return Some(Motif::Hidden);
        }
        let id = self.cards.get(self.focus?)?.action.as_ref()?.wire_id()?;
        let composition = &s.definition["meta"]["ozma_ir"]["composition"];
        let key = id.to_string();
        let level = |kind| reading(s, &composition["readings"][&key], kind);
        Some(match composition["motifs"].get(&key)?.as_str()? {
            "cinema" => Motif::Cinema,
            "audio" => Motif::Audio,
            "workspace" => Motif::Workspace(level("progress")),
            "lighting" => match self.brightness_preview() {
                Some(draft)
                    if composition["intent_action"] == id && level("brightness").is_some() =>
                {
                    Motif::LightingPreview(draft)
                }
                _ => Motif::Lighting(level("brightness")),
            },
            "play" => Motif::Play,
            "time" => Motif::Time(level("remaining")),
            _ => return None,
        })
    }

    pub fn ambient_home(&self) -> bool {
        self.page.as_deref() == Some("ambient")
            && matches!(&self.event,
            Event::Display(s) if s.definition["layout"]["ambient_page"] == "ambient")
    }
    pub fn expire_peaks(&mut self, now: Instant) -> bool {
        let mut dirty = false;
        for c in &mut self.cards {
            if c.peak.is_some_and(|(_, until)| until <= now) {
                c.peak = None;
                dirty = true;
            }
        }
        dirty
    }
    pub fn page(&self) -> Option<&str> {
        self.page.as_deref()
    }

    /// Returns whether the previous definition and local navigation survived.
    pub fn update(&mut self, event: Event) -> bool {
        let same = matches!((&self.event, &event), (Event::Display(last), Event::Display(s))
            if last.generation == s.generation && last.definition == s.definition);
        if !same {
            self.replace_notice(&event, Instant::now());
            self.history.clear();
            self.page = match &event {
                Event::Display(s) => start_page(&s.definition["layout"]).map(str::to_owned),
                _ => None,
            };
        }
        self.event = event;
        self.rebuild(same, None);
        same
    }

    fn rebuild(&mut self, same: bool, restore: Option<usize>) {
        let prev = self
            .focus
            .filter(|_| same)
            .and_then(|i| self.cards.get(i)?.action.clone());
        let old = std::mem::take(&mut self.cards);
        self.theme = Theme::default();
        self.panels = Panels::default();
        self.title.clear();
        if let Event::Display(s) = &self.event {
            let shell = &s.definition["layout"];
            (self.theme, self.panels) = appearance::defaults(&s.definition);
            self.theme = self.theme.styled(&s.definition, s);
            let raw = if let Some(page) = &self.page {
                self.theme = self.theme.styled(shell, s);
                &shell["pages"][page]
            } else {
                shell
            };
            let translated = translate(raw);
            let root = translated.as_ref().unwrap_or(raw);
            self.theme = self.theme.styled(root, s);
            let fallback = match &s.definition["meta"]["ozma_ir"]["composition"] {
                c if c.get("intent_action").is_some() => json!("Controls"),
                c if c.get("media_action").is_some() => json!("Playback"),
                _ => s.definition["id"].clone(),
            };
            self.title = text(
                root.get("name")
                    .or_else(|| root.get("title"))
                    .unwrap_or(&fallback),
                s,
            );
            // Reserve the same strip for the whole page so focus and editing
            // never move targets underneath the pointer.
            let seek = s.definition["meta"]["ozma_ir"]["composition"]["adjustments"]
                .as_object()
                .is_some_and(|a| a.values().any(|v| v["param"] == "seek"));
            layout(
                root,
                s,
                Area {
                    x: 54,
                    y: 158,
                    w: 1172,
                    h: if seek { 336 } else { 452 },
                },
                &mut self.cards,
                0,
                self.theme,
            );
            // Reclaim space only from a full-height transport row. Preserve
            // authored grid geometry and keep targets stable across focus changes.
            if seek
                && self.cards.iter().all(|c| c.area.h == 336)
                && self
                    .cards
                    .iter()
                    .any(|c| matches!(&c.action, Some(Target::Adjust(a)) if a.is_seek()))
            {
                for card in &mut self.cards {
                    card.area.h = 128;
                }
            }
            for card in &mut self.cards {
                match &card.action {
                    Some(Target::Page(p)) if self.page.as_ref() == Some(p) => card.action = None,
                    Some(Target::Back) if self.history.is_empty() => card.action = None,
                    _ => {}
                }
            }
            let now = Instant::now();
            for (i, c) in self
                .cards
                .iter_mut()
                .enumerate()
                .filter(|(_, c)| c.kind == "vu_meter")
            {
                let Some(f) = c.fraction else { continue };
                let previous = old.get(i).filter(|p| same && p.metric == c.metric);
                c.peak = previous
                    .and_then(|p| p.peak)
                    .filter(|(_, until)| *until > now);
                if let Some(last) = previous.and_then(|p| p.fraction) {
                    if last > f && !c.hold.is_zero() && c.peak.is_none_or(|(peak, _)| peak <= last)
                    {
                        c.peak = Some((last, now + c.hold));
                    }
                }
                if c.peak.is_some_and(|(peak, _)| f >= peak) {
                    c.peak = None;
                }
            }
            for (i, c) in self
                .cards
                .iter_mut()
                .enumerate()
                .filter(|(_, c)| matches!(c.kind.as_str(), "chart" | "sparkline"))
            {
                if let Some(prev) = old.get(i).filter(|p| same && p.metric == c.metric) {
                    c.points.clone_from(&prev.points);
                }
                if let Some(x) = c.sample {
                    c.points.push((now, x));
                }
                c.points
                    .retain(|(t, _)| now.duration_since(*t).as_secs_f64() <= c.seconds);
                c.points.drain(..c.points.len().saturating_sub(c.limit));
            }
        }
        self.focus = restore
            .or(self.focus.filter(|_| same))
            .filter(|&i| self.cards.get(i).is_some_and(|c| c.action.is_some()))
            .or_else(|| {
                self.cards
                    .iter()
                    .position(|c| prev.is_some() && c.action == prev)
            })
            .or_else(|| {
                let Event::Display(s) = &self.event else {
                    return None;
                };
                let start = s.definition["layout"]["start_action_id"].as_u64()?;
                self.cards.iter().position(|c| {
                    c.action.as_ref().and_then(Target::wire_id).map(u64::from) == Some(start)
                })
            })
            .or_else(|| self.cards.iter().position(|c| c.action.is_some()));

        // Translate the entire grid so even tiny targets and spatial distances
        // survive unchanged. The feature itself never enters the card list.
        self.feature = self.focus.is_some()
            && !self.ambient_home()
            && matches!(&self.event, Event::Display(s) if {
                let hint = &s.definition["meta"]["ozma_ir"]["composition"];
                hint["mode"] == "feature" && hint["anchor"] == "focus"
            });
        self.refresh_edit(same);
        if !same || !self.picker_current() {
            self.picker = None;
        }
        if !same || (self.edit.is_none() && self.picker.is_none()) {
            self.scan = None;
        }
        if self.contrast {
            for t in
                std::iter::once(&mut self.theme).chain(self.cards.iter_mut().map(|c| &mut c.theme))
            {
                t.background = 0;
                t.panel = 0;
                t.foreground = 0xffffff;
                t.muted = 0xffffff;
                t.accent = 0xffff00;
                t.track = 0x595959;
            }
        }
        if !same
            || self
                .feature_image
                .as_ref()
                .is_some_and(|im| !im.matches(self))
        {
            self.feature_image = None;
        }
        if self.feature {
            for c in &mut self.cards {
                c.area.y += 54;
            }
        }
    }

    fn back(&mut self) -> Option<Action> {
        let Some((page, focus)) = self.history.pop_back() else {
            return Some(Action::Quit);
        };
        self.page = Some(page);
        self.rebuild(false, Some(focus));
        None
    }

    pub fn activate(&mut self, index: usize) -> Option<Action> {
        if self.picker.is_some() {
            return None;
        }
        let target = self.cards.get(index)?.action.clone()?;
        if self.blocked_media(target.wire_id()) {
            return None;
        }
        if self.notice.is_some_and(|n| !n.consumed) {
            self.notice = None;
        }
        if self.focus != Some(index) {
            self.feature_image = None;
        }
        self.edit = None;
        self.scan = None;
        self.focus = Some(index);
        match target {
            Target::Choices(id) => {
                self.picker = Some(Picker::new(index, id));
                None
            }
            Target::Adjust(c) => {
                self.begin_edit(index, &c);
                None
            }
            Target::Wire(action) => Some(action),
            Target::Back => self.back(),
            Target::Page(page) => {
                let previous = self.page.replace(page)?;
                if self.history.len() == HISTORY_LIMIT {
                    self.history.pop_front();
                }
                self.history.push_back((previous, index));
                self.rebuild(false, None);
                None
            }
        }
    }
    fn scan_options(&self) -> &'static [(Key, &'static str)] {
        if let Some(p) = &self.picker {
            if p.row == 4 {
                return &[
                    (Key::Up, "Previous row"),
                    (Key::Back, "Cancel"),
                    (Key::Ok, "Apply"),
                ];
            }
            return &[
                (Key::Right, "Change choice"),
                (Key::Down, "Next row"),
                (Key::Up, "Previous row"),
                (Key::Back, "Cancel"),
            ];
        }
        if self.edit.is_some() {
            return self.edit_options();
        }
        &[]
    }

    pub(crate) fn scan_label(&self) -> Option<&'static str> {
        Some(self.scan_options().get(self.scan?)?.1)
    }

    pub fn key(&mut self, mut key: Key) -> Option<Action> {
        let scanning = matches!(key, Key::Next | Key::Previous);
        let options = self.scan_options();
        if scanning && !options.is_empty() {
            let n = options.len();
            self.scan = Some(if key == Key::Next {
                self.scan.map_or(0, |i| (i + 1) % n)
            } else {
                (self.scan.unwrap_or(0) + n - 1) % n
            });
            return None;
        }
        if let Some(index) = self.scan.take() {
            if key == Key::Ok {
                key = options.get(index)?.0;
                if !matches!(key, Key::Back | Key::Ok) {
                    self.scan = Some(index);
                }
            }
        }
        if self.picker.is_some() {
            let result = self.picker_key(key);
            if self.scan.is_some() && self.scan_options() != options {
                self.scan = Some(0);
            }
            if self.picker.is_none() {
                self.scan = None;
            }
            return result;
        }
        if self.edit.is_some() && key != Key::Quit {
            return self.edit_key(key);
        }
        if key == Key::Back {
            return self.back();
        }
        if key == Key::Quit {
            self.edit = None;
            return Some(Action::Quit);
        }
        let i = self.focus?;
        if key == Key::Ok {
            return self.activate(i);
        }
        if !scanning
            && matches!(&self.event, Event::Display(s) if s.definition["layout"]["navigation"] == "spatial")
        {
            let center = |a: Area| (a.x + a.w / 2, a.y + a.h / 2);
            let (x, y) = center(self.cards[i].area);
            let next = self
                .cards
                .iter()
                .enumerate()
                .filter_map(|(index, card)| {
                    card.action.as_ref()?;
                    let (u, v) = center(card.area);
                    match key {
                        Key::Up if v < y => Some((y - v, x.abs_diff(u), index)),
                        Key::Down if v > y => Some((v - y, x.abs_diff(u), index)),
                        Key::Left if u < x && v == y => Some((0, x - u, index)),
                        Key::Right if u > x && v == y => Some((0, u - x, index)),
                        _ => None,
                    }
                })
                .min();
            if let Some((_, _, index)) = next {
                if i != index {
                    self.feature_image = None;
                }
                self.focus = Some(index);
            }
            return None;
        }
        let n = self.cards.len();
        let reverse = matches!(key, Key::Left | Key::Up | Key::Previous);
        self.focus = (1..=n)
            .map(|k| {
                if reverse {
                    (i + n - k) % n
                } else {
                    (i + k) % n
                }
            })
            .find(|&j| self.cards[j].action.is_some());
        if self.focus != Some(i) {
            self.feature_image = None;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn contrast_overrides_authored_styles_without_moving_targets() {
        let mut m = Model::default();
        let mut s = crate::load("examples/pages.json").unwrap();
        s.definition["layout"]["pages"]["home"]["children"][1]["color"] = json!("#444444");
        m.update(Event::Display(s.clone()));
        let before = m.cards[1].area;
        let focus = m.focus;
        m.contrast = true;
        assert!(m.update(Event::Display(s)));
        let after = m.cards[1].area;
        assert_eq!(
            (before.x, before.y, before.w, before.h),
            (after.x, after.y, after.w, after.h)
        );
        assert_eq!(focus, m.focus);
        let t = m.cards[1].theme;
        assert_eq!(
            (t.background, t.panel, t.foreground, t.accent),
            (0, 0, 0xffffff, 0xffff00)
        );
    }

    #[test]
    fn spatial_start_edges_and_disabled_cards() {
        let mut m = Model::default();
        let mut s = crate::load("examples/studio.json").unwrap();
        let card = |id| json!({"type":"text", "action_id":id});
        s.definition["actions"] =
            json!([{"id":1,"key":"one"},{"id":2,"key":"two"},{"id":3,"key":"three"}]);
        s.definition["layout"] = json!({"type":"column","navigation":"spatial","start_action_id":3,
            "children":[{"type":"row","children":[card(1),card(2)]},
                         {"type":"row","children":[{"type":"text","disabled":true},card(3)]}]});
        m.update(Event::Display(s));
        assert_eq!(m.focus, Some(3));
        for (key, expected) in [
            (Key::Left, 3),
            (Key::Up, 1),
            (Key::Right, 1),
            (Key::Left, 0),
            (Key::Down, 3),
        ] {
            m.key(key);
            assert_eq!(m.focus, Some(expected));
        }
    }
    #[test]
    fn pages_share_live_values_and_wire_generation() {
        let mut m = Model::default();
        let mut s = crate::load("examples/pages.json").unwrap();
        s.generation = 42;
        m.update(Event::Display(s.clone()));
        assert_eq!(m.focus, Some(1));
        assert_eq!(m.activate(usize::MAX), None);
        assert_eq!(m.activate(0), None);
        assert_eq!(m.key(Key::Ok), None);
        assert_eq!(m.title, "Audio");
        s.values.insert("source".into(), json!("Phone"));
        m.update(Event::Display(s));
        assert_eq!(m.cards[0].value, "Select Phone");
        assert_eq!(
            m.key(Key::Ok),
            Some(Action::Invoke {
                id: 7,
                generation: 42,
                params: json!({"source":"Phone"})
            })
        );
        assert_eq!(m.key(Key::Right), None);
        assert_eq!(m.key(Key::Ok), None);
        assert_eq!(m.cards[0].value, "Now playing: Phone");
        assert_eq!(m.focus, Some(1));
        assert_eq!(m.key(Key::Back), Some(Action::Quit));
    }

    #[test]
    fn history_is_bounded_and_reset_on_replacement() {
        let mut m = Model::default();
        let mut s = crate::load("examples/pages.json").unwrap();
        s.definition["layout"]["pages"]["audio"]["children"][1]["navigate"] = json!("home");
        m.update(Event::Display(s.clone()));
        for _ in 0..HISTORY_LIMIT + 5 {
            assert_eq!(m.activate(1), None);
        }
        assert_eq!(m.history.len(), HISTORY_LIMIT);
        assert_eq!(m.key(Key::Quit), Some(Action::Quit));
        assert_eq!(m.key(Key::Back), None);
        assert_eq!(m.title, "Studio");
        m.activate(1);
        s.generation += 1;
        m.update(Event::Display(s.clone()));
        assert_eq!(m.title, "Studio");
        assert_eq!(m.key(Key::Back), Some(Action::Quit));
        m.activate(1);
        s.definition["layout"]["pages"]["home"]["name"] = json!("New");
        m.update(Event::Display(s));
        assert_eq!(m.title, "New");
        assert_eq!(m.key(Key::Back), Some(Action::Quit));
        m.activate(1);
        m.update(Event::Status("Offline".into()));
        assert_eq!(m.key(Key::Back), Some(Action::Quit));
    }

    #[test]
    fn invalid_or_disabled_links_are_inert() {
        let mut m = Model::default();
        let mut s = crate::load("examples/pages.json").unwrap();
        s.definition["layout"]["pages"]["home"]["children"] = json!([
            {"navigate":"unknown"}, {"navigate":"home"}, {"navigate":{"back":true}},
            {"navigate":"audio", "disabled":true}, {"navigate":"audio","action":"select"},
            {"navigate":"audio", "enabled_when":{"source":"Phone"}}
        ]);
        m.update(Event::Display(s.clone()));
        assert_eq!(m.focus, None);
        s.values.insert("source".into(), json!("Phone"));
        m.update(Event::Display(s));
        assert_eq!(m.focus, Some(5));
        assert_eq!(m.activate(5), None);
        assert_eq!(m.title, "Audio");
    }

    #[test]
    fn peak_hold_expires_without_another_sample() {
        let mut m = Model::default();
        let mut s = crate::load("examples/studio.json").unwrap();
        s.definition["layout"]["children"][0]["children"][0]["type"] = json!("vu_meter");
        m.update(Event::Display(s.clone()));
        s.values.insert("cpu".into(), json!(5));
        m.update(Event::Display(s));
        let (level, until) = m.cards[0].peak.unwrap();
        assert_eq!(level, 0.32);
        assert!(m.expire_peaks(until));
        assert!(!m.expire_peaks(until));
    }
    use super::*;
    #[test]
    fn ir_uses_wire_ids_and_retains_style_and_actions() {
        let mut s = crate::load("examples/studio.json").unwrap();
        s.definition["layout"] = json!({"widget_ir":[{
            "kind":"gauge","id":"meter","binding":{"metric":"memory","unit":"%"},
            "source":{"format":"test","source_hash":"a".repeat(64)},
            "domain":{"min":0,"max":100,"thresholds":[{"at":60,"severity":"warning","color":"#e85"}]},
            "typography":{"size_pt":24},"actions":[{"key":"audio","params":{"source":"{source}"}}]
        }]});
        let mut m = Model::default();
        m.update(Event::Display(s));
        assert_eq!(m.cards[0].fraction, Some(0.68));
        assert_eq!(m.cards[0].theme.accent, 0xee8855);
        assert_eq!(m.cards[0].theme.size, Some(32.));
        assert_eq!(
            m.key(Key::Ok),
            Some(Action::Invoke {
                id: 11,
                generation: 1,
                params: json!({"source":"Workstation"})
            })
        );
    }
    #[test]
    fn history_is_bounded_and_generation_scoped() {
        let mut s = crate::load("examples/rich.json").unwrap();
        let n = &mut s.definition["layout"]["widgets"][1];
        n["samples"] = json!([]);
        n["history"] = json!({"retention_points":3});
        let mut m = Model::default();
        for x in 0..5 {
            s.values.insert("latency".into(), json!(x));
            m.update(Event::Display(s.clone()));
        }
        assert_eq!(
            m.cards[1].points.iter().map(|p| p.1).collect::<Vec<_>>(),
            vec![2., 3., 4.]
        );
        s.generation += 1;
        m.update(Event::Display(s));
        assert_eq!(m.cards[1].points.len(), 1);
    }
    #[test]
    fn rich_preview_draws_an_arc_and_plot() {
        let mut m = Model::default();
        m.update(Event::Display(crate::load("examples/rich.json").unwrap()));
        let mut canvas = crate::view::Canvas::new();
        let pixels = canvas.draw(&m);
        assert_eq!(pixels[0], 0xff101326);
        assert_eq!(pixels[172 * 1280 + 204], 0xffffc675);
        assert!(pixels[350 * 1280..420 * 1280].contains(&0xff84e7ff));
    }
    #[test]
    fn actions_follow_definition_bindings_and_focus_is_cleared() {
        let mut m = Model::default();
        let mut s = crate::load("examples/studio.json").unwrap();
        let n = &mut s.definition["layout"]["children"][2]["children"][0];
        n["enabled_when"] = json!({"source":"Workstation"});
        n["params"] = json!({"selected":"{source}","number":"{cpu}"});
        m.update(Event::Display(s.clone()));
        assert_eq!(m.cards[0].fraction, Some(0.32));
        assert_eq!(m.cards[3].value, "Workstation   →   Lounge");
        assert_eq!(
            m.key(Key::Ok),
            Some(Action::Invoke {
                id: 7,
                generation: 1,
                params: json!({"selected":"Workstation","number":32})
            })
        );
        s.values.remove("source");
        s.definition["actions"][1]["requires_confirmation"] = json!(true);
        m.update(Event::Display(s));
        assert_eq!(m.key(Key::Ok), None);
        m.update(Event::Status("Disconnected".into()));
        assert!(m.cards.is_empty());
        assert_eq!(m.key(Key::Back), Some(Action::Quit));
    }
}
