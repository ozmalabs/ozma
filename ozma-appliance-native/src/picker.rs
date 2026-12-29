use super::{Action, Event, Key, Model, Snapshot, Target, Value};
use serde_json::json;
use std::collections::HashSet;

const FIELDS: [&str; 4] = ["edition_id", "representation_id", "audio_id", "subtitle_id"];

fn schema() -> Value {
    json!({"edition_id":"string","representation_id":"string","audio_id":"string?","subtitle_id":"string?"})
}

fn decoded(v: &Value) -> Option<Value> {
    serde_json::from_str(v.as_str()?).ok()
}

// A missing projection must not turn an Apply action into a plain invocation.
pub(super) fn declares_choices(v: &Value) -> bool {
    let parsed = decoded(v);
    let v = parsed.as_ref().unwrap_or(v);
    FIELDS
        .iter()
        .all(|k| v["properties"].get(k).is_some() || v.get(k).is_some())
}

fn valid_schema(v: &Value) -> bool {
    let parsed = decoded(v);
    let v = parsed.as_ref().unwrap_or(v);
    v == &schema()
}

fn valid_items(items: &Value, fields: usize) -> Option<&[Value]> {
    let items = items.as_array()?;
    let mut ids = HashSet::new();
    for item in items {
        let id = item["id"].as_str()?;
        let label = item["label"].as_str()?;
        if item.as_object()?.len() != fields
            || id.len() != 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || !ids.insert(id)
            || label.len() > 512
            || label.trim().is_empty()
            || label.chars().any(char::is_control)
        {
            return None;
        }
    }
    Some(items)
}

pub(super) fn bind(
    s: &Snapshot,
    node: &Value,
    action: &Value,
    id: u32,
    project: &Value,
) -> Option<Target> {
    let key = action["key"].as_str()?;
    if key.trim().is_empty()
        || s.definition["actions"]
            .as_array()?
            .iter()
            .filter(|a| a["id"] == id || a["key"] == key)
            .count()
            != 1
        || action
            .get("requires_confirmation")
            .is_some_and(|v| v != false)
        || ["params", "action_params", "actionParams"]
            .iter()
            .any(|k| node.get(k).is_some_and(|v| v != &json!({})))
        || !valid_schema(&action["params_schema"])
        || project.as_object()?.len() != 1
    {
        return None;
    }
    let editions = valid_items(&project["editions"], 3)?;
    editions.first()?;
    for edition in editions {
        let reps = valid_items(&edition["representations"], 4)?;
        reps.first()?;
        for rep in reps {
            valid_items(&rep["audio"], 2)?;
            valid_items(&rep["subtitles"], 2)?;
        }
    }
    Some(Target::Choices(id))
}

#[derive(Clone, PartialEq)]
pub(crate) struct Picker {
    index: usize,
    id: u32,
    pub row: usize,
    selected: [usize; 4],
}

impl Picker {
    pub(super) fn new(index: usize, id: u32) -> Self {
        Self {
            index,
            id,
            row: 0,
            selected: [0; 4],
        }
    }
    fn lists<'a>(&self, s: &'a Snapshot) -> Option<[&'a [Value]; 4]> {
        let editions = s.definition["meta"]["ozma_ir"]["composition"]["choices"]
            [self.id.to_string()]["editions"]
            .as_array()?;
        let reps = editions.get(self.selected[0])?["representations"].as_array()?;
        let rep = reps.get(self.selected[1])?;
        Some([
            editions,
            reps,
            rep["audio"].as_array()?,
            rep["subtitles"].as_array()?,
        ])
    }
    fn counts(lists: [&[Value]; 4]) -> [usize; 4] {
        [
            lists[0].len(),
            lists[1].len(),
            lists[2].len().max(1),
            lists[3].len() + 1,
        ]
    }
    fn items<'a>(&self, lists: [&'a [Value]; 4]) -> [Option<&'a Value>; 4] {
        let [e, r, a, s] = self.selected;
        [
            lists[0].get(e),
            lists[1].get(r),
            lists[2].get(a),
            s.checked_sub(1).and_then(|i| lists[3].get(i)),
        ]
    }
    pub(crate) fn rows<'a>(&self, s: &'a Snapshot) -> Option<[(&'a str, usize, usize); 4]> {
        let lists = self.lists(s)?;
        let counts = Self::counts(lists);
        let items = self.items(lists);
        Some(std::array::from_fn(|i| {
            (
                items[i]
                    .and_then(|v| v["label"].as_str())
                    .unwrap_or(if i == 2 { "Default" } else { "Off" }),
                self.selected[i] + 1,
                counts[i],
            )
        }))
    }
}

impl Model {
    pub(super) fn picker_current(&self) -> bool {
        self.picker.as_ref().is_some_and(|p| {
            self.focus == Some(p.index)
                && self
                    .cards
                    .get(p.index)
                    .is_some_and(|c| c.action == Some(Target::Choices(p.id)))
        })
    }
    pub(super) fn picker_key(&mut self, key: Key) -> Option<Action> {
        let current = self.picker_current();
        let mut p = self.picker.take()?;
        if key == Key::Quit {
            return Some(Action::Quit);
        }
        if !current || key == Key::Back {
            return None;
        }
        let Event::Display(s) = &self.event else {
            return None;
        };
        let lists = p.lists(s)?;
        let row = p.row;
        match key {
            Key::Up => p.row = row.saturating_sub(1),
            Key::Ok if row == 4 => {
                let ids = p.items(lists).map(|x| x.map(|v| &v["id"]));
                return Some(Action::Invoke {
                    id: p.id,
                    generation: s.generation,
                    params: json!({
                        "edition_id":ids[0]?,"representation_id":ids[1]?,"audio_id":ids[2],"subtitle_id":ids[3]
                    }),
                });
            }
            Key::Down | Key::Ok => p.row = (row + 1).min(4),
            Key::Left | Key::Right if row < 4 => {
                let count = Picker::counts(lists)[row];
                if count > 1 {
                    p.selected[row] =
                        (p.selected[row] + if key == Key::Right { 1 } else { count - 1 }) % count;
                    if row < 2 {
                        p.selected[row + 1..].fill(0);
                    }
                }
            }
            _ => {}
        }
        self.picker = Some(p);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::Canvas;
    use std::io::Write;

    fn movie() -> Snapshot {
        Snapshot {
            generation: 42,
            values: Default::default(),
            definition: json!({
                "actions":[{"id":73,"key":"options","params_schema":schema()},{"id":5,"key":"other"}],
                "layout":{"name":"Movie night","navigation":"spatial","type":"row","children":[
                {"label":"The Last Crossing","text":"Playback options","action":"options","params":{}},
                    {"label":"More films","text":"Browse the library","action_id":5}]},
                "meta":{"ozma_ir":{"composition":{"mode":"feature","anchor":"focus",
                    "media":{"73":{"asset":"a".repeat(64),"role":"backdrop","caption":"2026  ·  1 h 54 min"}},
                    "choices":{"73":{"editions":[
                        {"id":"1".repeat(64),"label":"Director’s cut","representations":[
                            {"id":"2".repeat(64),"label":"Version 1 · 3840 × 2160","audio":[
                                {"id":"3".repeat(64),"label":"Audio 1 · English"},
                                {"id":"4".repeat(64),"label":"Audio 2 · English · Audio description"}],
                             "subtitles":[{"id":"5".repeat(64),"label":"Subtitle 1 · English · SDH"}]},
                            {"id":"6".repeat(64),"label":"Version 2 · 1920 × 1080","audio":[],"subtitles":[]}]},
                        {"id":"7".repeat(64),"label":"Theatrical release","representations":[
                            {"id":"8".repeat(64),"label":"Version 1 · 1920 × 1080","audio":[],"subtitles":[]}]}
                    ]}}
                }}}
            }),
        }
    }

    #[test]
    fn switch_picker_moves_rows_and_returns_to_opener() {
        use Key::*;
        let mut m = Model::default();
        m.update(Event::Display(movie()));
        let opening = m.focus;
        for k in [Ok, Next, Ok, Next, Ok, Ok, Ok, Ok] {
            assert_eq!(m.key(k), None);
        }
        assert_eq!(m.picker.as_ref().unwrap().row, 4);
        assert_eq!(m.key(Next), None);
        assert_eq!(m.scan_label(), Some("Cancel"));
        assert_eq!(m.key(Ok), None);
        assert!(m.picker.is_none());
        assert_eq!(m.focus, opening);
        assert_eq!(m.scan_label(), None);
    }

    #[test]
    fn only_apply_invokes_and_parent_changes_reset_descendants() {
        use Key::*;
        let mut m = Model::default();
        let mut s = movie();
        s.definition["actions"][0]["params_schema"] = json!(schema().to_string());
        m.update(Event::Display(s.clone()));
        for k in [Ok, Down, Ok, Right, Down, Right, Down] {
            assert_eq!(m.key(k), None);
        }
        assert_eq!(m.activate(1), None);
        assert!(m.update(Event::Display(s)));
        assert_eq!(
            m.key(Ok),
            Some(Action::Invoke {
                id: 73,
                generation: 42,
                params: json!({
            "edition_id":"1".repeat(64),"representation_id":"2".repeat(64),"audio_id":"4".repeat(64),"subtitle_id":"5".repeat(64)})
            })
        );
        for k in [
            Ok, Down, Down, Left, Down, Right, Up, Up, Right, Up, Right, Down, Down, Down, Down,
        ] {
            assert_eq!(m.key(k), None);
        }
        assert_eq!(
            m.key(Ok),
            Some(Action::Invoke {
                id: 73,
                generation: 42,
                params: json!({
            "edition_id":"7".repeat(64),"representation_id":"8".repeat(64),"audio_id":null,"subtitle_id":null})
            })
        );
        assert_eq!(m.key(Ok), None);
        assert_eq!(m.key(Back), None);
        assert!(m.picker.is_none());
    }

    #[test]
    fn invalid_or_replaced_choices_are_inert() {
        let mut m = Model::default();
        for (path, value) in [
            ("/actions/0/params_schema/audio_id", json!("string")),
            ("/layout/children/0/params", json!({"audio_id":"bad"})),
            ("/meta/ozma_ir/composition/choices", json!({})),
            ("/meta/ozma_ir/composition/choices/73/editions", json!([])),
            (
                "/meta/ozma_ir/composition/choices/73/editions/0/representations/0/audio/1/id",
                json!("3".repeat(64)),
            ),
        ] {
            let mut s = movie();
            *s.definition.pointer_mut(path).unwrap() = value;
            m.update(Event::Display(s));
            assert!(m.cards[0].action.is_none(), "{path}");
        }
        let mut s = movie();
        s.definition["layout"]["children"][0]["enabled_when"] = json!({"ready":true});
        s.values.insert("ready".into(), json!(true));
        m.update(Event::Display(s.clone()));
        m.key(Key::Ok);
        s.generation += 1;
        m.update(Event::Display(s.clone()));
        assert!(m.picker.is_none());
        m.key(Key::Ok);
        s.values.clear();
        m.update(Event::Display(s));
        assert!(m.picker.is_none());
    }

    fn fixture() -> Vec<u8> {
        let mut bytes = vec![];
        let mut enc = png::Encoder::new(&mut bytes, 320, 180);
        enc.set_color(png::ColorType::Rgb);
        let mut rgb = vec![];
        for y in 0..180i32 {
            for x in 0..320i32 {
                let ridge = (x as f32 / 38.).sin() * 15.;
                let color = if y > 123 - ridge as i32 {
                    [23, 36, 54]
                } else if y > 99 + ridge as i32 {
                    [60, 74, 104]
                } else if (x - 195).pow(2) + (y - 77).pow(2) < 22 * 22 {
                    [255, 231, 174]
                } else {
                    [65 + y as u8, 76 + y as u8 / 2, 145]
                };
                rgb.extend(color);
            }
        }
        enc.write_header().unwrap().write_image_data(&rgb).unwrap();
        bytes
    }

    #[test]
    fn asset_and_picker_repaint_and_clear() {
        let mut s = movie();
        let mut m = Model::default();
        let mut c = Canvas::new();
        m.update(Event::Display(s.clone()));
        let fallback = c.draw(&m).to_vec();
        let asset = "a".repeat(64);
        let bytes = fixture();
        assert!(m.set_feature_png(&asset, &bytes));
        assert!(c.draw(&m) != fallback);
        for k in [Key::Ok, Key::Right, Key::Back, Key::Right, Key::Left] {
            m.key(k);
            assert!(c.draw(&m) == Canvas::new().draw(&m));
        }
        assert!(c.draw(&m) == fallback);
        for (id, data) in [("bad", &bytes[..]), (&asset[..], &bytes[..5])] {
            assert!(m.set_feature_png(&asset, &bytes));
            assert!(!m.set_feature_png(id, data));
            assert!(c.draw(&m) == fallback);
        }
        assert!(m.set_feature_png(&asset, &bytes));
        s.definition["meta"]["ozma_ir"]["composition"]["artwork"] = json!(false);
        m.update(Event::Display(s));
        assert!(m.feature_asset().is_none());
        assert!(!m.set_feature_png(&asset, &bytes));
        assert!(c.draw(&m) == Canvas::new().draw(&m));
    }

    #[test]
    #[ignore = "writes PPM previews to OZMA_PICKER_DIR"]
    fn picker_screenshots() {
        let dir = std::path::PathBuf::from(std::env::var_os("OZMA_PICKER_DIR").unwrap());
        let path = dir.join("feature.png");
        let bytes = if path.exists() {
            assert!(path.metadata().unwrap().len() <= 256 * 1024);
            std::fs::read(path).unwrap()
        } else {
            fixture()
        };
        let mut m = Model::default();
        let mut snapshot = movie();
        let projected = dir.join("choices.json");
        if projected.exists() {
            let composition = &mut snapshot.definition["meta"]["ozma_ir"]["composition"];
            composition["choices"]["73"] =
                serde_json::from_slice(&std::fs::read(&projected).unwrap()).unwrap();
        }
        m.update(Event::Display(snapshot));
        assert!(m.set_feature_png(&"a".repeat(64), &bytes));
        let mut canvas = Canvas::new();
        for name in ["feature", "picker"] {
            if name == "picker" {
                for k in [
                    Key::Ok,
                    Key::Down,
                    Key::Down,
                    Key::Down,
                    Key::Right,
                    Key::Up,
                ] {
                    m.key(k);
                }
                assert!(m.picker.is_some());
            }
            let mut out = std::io::BufWriter::new(
                std::fs::File::create(dir.join(format!("{name}.ppm"))).unwrap(),
            );
            write!(out, "P6\n1280 720\n255\n").unwrap();
            for pixel in canvas.draw(&m) {
                out.write_all(&pixel.to_be_bytes()[1..]).unwrap();
            }
            out.flush().unwrap();
        }
        if projected.exists() {
            m.key(Key::Down);
            m.key(Key::Down);
            let Some(Action::Invoke { id: 73, params, .. }) = m.key(Key::Ok) else {
                panic!("Expected a single picker submission");
            };
            std::fs::write(
                dir.join("submitted.json"),
                serde_json::to_vec(&params).unwrap(),
            )
            .unwrap();
        }
    }
}
