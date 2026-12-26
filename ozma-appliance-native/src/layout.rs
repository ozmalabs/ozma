use crate::{Action, Event, Key, Snapshot};
use serde_json::{json, Value};

#[derive(Clone, Copy)]
pub struct Area {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}
pub struct Card {
    pub area: Area,
    pub label: String,
    pub value: String,
    pub fraction: Option<f64>,
    pub action: Option<Action>,
}
pub struct Model {
    pub event: Event,
    pub cards: Vec<Card>,
    pub title: String,
    pub focus: Option<usize>,
}
impl Default for Model {
    fn default() -> Self {
        Self {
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

fn layout(n: &Value, s: &Snapshot, b: Area, out: &mut Vec<Card>, depth: u8) {
    if depth > 12 || out.len() >= 64 || b.w < 40 || b.h < 16 || !n.is_object() {
        return;
    }
    let kind = n["type"].as_str().unwrap_or("text");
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
            layout(child, s, cell, out, depth + 1);
        }
        return;
    }
    let field = s.definition["fields"].as_array().and_then(|fs| {
        fs.iter()
            .find(|f| n["metric"] == f["key"] || n["field"] == f["id"] || n["field"] == f["key"])
    });
    let key = field.and_then(|f| f["key"].as_str());
    let v = key.and_then(|k| s.values.get(k));
    let label = text(n.get("label").unwrap_or(&n["title"]), s);
    let mut value = if n["text"].is_string() {
        text(&n["text"], s)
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
    let fraction = if matches!(kind, "bar" | "progress" | "gauge") && max > min {
        v.and_then(Value::as_f64)
            .map(|v| ((v - min) / (max - min)).clamp(0., 1.))
    } else {
        None
    };
    let action = bind(n, s);
    let label = if label.is_empty() && value.is_empty() {
        n["action"]
            .as_str()
            .unwrap_or("Unsupported widget")
            .to_owned()
    } else {
        label
    };
    out.push(Card {
        area: b,
        label,
        value,
        fraction,
        action,
    });
}

impl Model {
    pub fn update(&mut self, event: Event) {
        let prev = self.focus.and_then(|i| self.cards[i].action.clone());
        self.cards.clear();
        self.title.clear();
        if let Event::Display(s) = &event {
            let root = &s.definition["layout"];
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
            );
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
    use super::*;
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
