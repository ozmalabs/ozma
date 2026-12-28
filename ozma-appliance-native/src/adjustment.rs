use super::{Action, Event, Key, Model, Snapshot, Target, Value};
use serde_json::json;

#[derive(Clone, PartialEq)]
pub struct Control {
    pub(super) id: u32,
    param: String,
    min: u32,
    max: u32,
    step: u32,
    unit: String,
    actual: u32,
    chapters: Vec<(u64, u64, String)>,
}

impl Control {
    fn is_seek(&self) -> bool {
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

fn timestamp(seconds: u32) -> String {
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
    if hint.as_object()?.len() != 6 + usize::from(hint.get("chapters").is_some())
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
    Some(Control {
        id,
        param: param.into(),
        min,
        max,
        step,
        unit: unit.into(),
        actual,
        chapters,
    })
}

impl Model {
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
            match key {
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
                    self.edit = Some(edit);
                    return Some(action);
                }
                _ => (),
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
        let actual = format!("Actual {}{}", c.actual, c.unit);
        Some(match &self.edit {
            None => format!("{actual}     ·     OK to adjust     ·     Arrows to select     ·     Back to exit"),
            Some(e) if e.waiting => format!("{actual}     ·     Waiting for {}{}     ·     Back to dismiss", e.preview, c.unit),
            Some(e) => format!("{actual}     ·     Preview {}{}     ·     Arrows to adjust     ·     OK to apply     ·     Back to cancel", e.preview, c.unit),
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
