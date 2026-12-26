use crate::{Action, Event, Key, Snapshot};
use serde_json::{json, Value};
use std::time::Instant;
#[path = "widgets/style.rs"]
mod style;
use style::{color, Theme};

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
    pub action: Option<Action>,
}
pub struct Model {
    pub theme: Theme,
    pub event: Event,
    pub cards: Vec<Card>,
    pub title: String,
    pub focus: Option<usize>,
}
impl Default for Model {
    fn default() -> Self {
        Self {
            theme: Theme::default(),
            event: Event::Status("Connecting…".into()),
            cards: vec![],
            title: String::new(),
            focus: None,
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
fn bind(n: &Value, s: &Snapshot) -> Option<Action> {
    let name = n["action"].as_str();
    let id = n["action_id"].as_u64().or_else(|| n["action"].as_u64());
    let a = s.definition["actions"].as_array()?.iter().find(|a| {
        (name.is_some() || id.is_some())
            && name.is_none_or(|k| a["key"] == k)
            && id.is_none_or(|i| a["id"] == i)
    })?;
    if a["requires_confirmation"] == true || n["disabled"] == true || n["enabled"] == false {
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
    Some(Action::Invoke {
        id: a["id"].as_u64()?.try_into().ok()?,
        generation: s.generation,
        params,
    })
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
    pub fn update(&mut self, event: Event) {
        let prev = self.focus.and_then(|i| self.cards[i].action.clone());
        let old = std::mem::take(&mut self.cards);
        self.theme = Theme::default();
        self.title.clear();
        if let Event::Display(s) = &event {
            let raw = &s.definition["layout"];
            let translated = translate(raw);
            let root = translated.as_ref().unwrap_or(raw);
            self.theme = self.theme.styled(&s.definition, s).styled(root, s);
            self.title = text(
                root.get("name")
                    .or_else(|| root.get("title"))
                    .unwrap_or(&s.definition["id"]),
                s,
            );
            layout(
                root,
                s,
                Area {
                    x: 54,
                    y: 158,
                    w: 1172,
                    h: 452,
                },
                &mut self.cards,
                0,
                self.theme,
            );
            let same = matches!(&self.event,Event::Display(last) if last.generation==s.generation && last.definition==s.definition);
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
        self.focus = self
            .cards
            .iter()
            .position(|c| prev.is_some() && c.action == prev)
            .or_else(|| self.cards.iter().position(|c| c.action.is_some()));
        self.event = event;
    }
    pub fn key(&mut self, key: Key) -> Option<Action> {
        if matches!(key, Key::Quit | Key::Back) {
            return Some(Action::Quit);
        }
        let i = self.focus?;
        if key == Key::Ok {
            return self.cards[i].action.clone();
        }
        let n = self.cards.len();
        let reverse = matches!(key, Key::Left | Key::Up);
        self.focus = (1..=n)
            .map(|k| {
                if reverse {
                    (i + n - k) % n
                } else {
                    (i + k) % n
                }
            })
            .find(|&j| self.cards[j].action.is_some());
        None
    }
}

#[cfg(test)]
mod tests {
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
