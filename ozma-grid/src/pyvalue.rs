// SPDX-License-Identifier: AGPL-3.0-only
//! The Python value semantics the legacy grid code relies on.
//!
//! `controller/grid.py` stores request values without type checks (legacy
//! defect 2), uses them as dictionary keys, compares them with `==`, tests
//! their truthiness and sorts Desks by `priority`. Parity means applying
//! the same rules to JSON values:
//!
//! * [`truthy`]: `None`, `False`, `0`, `0.0`, `""`, `[]`, `{}` are false;
//! * [`py_eq`]: `1 == 1.0 == True`, lists and dicts element-wise;
//! * [`hashable`]: lists and dicts cannot be dictionary keys (`TypeError`);
//! * [`py_cmp`]: the `<` order `sorted()` uses, `None` where Python raises;
//! * [`key_text`]: how `json.dumps` writes a non-string dictionary key.

use std::cmp::Ordering;

use serde_json::{Number, Value};

/// Python truthiness of a JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => number(n) != Num::Int(0) && n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Num {
    Int(i128),
    Float(f64),
}

fn number(n: &Number) -> Num {
    if let Some(i) = n.as_i64() {
        Num::Int(i as i128)
    } else if let Some(u) = n.as_u64() {
        Num::Int(u as i128)
    } else {
        Num::Float(n.as_f64().unwrap_or(f64::NAN))
    }
}

/// Numeric view: numbers and booleans (`True == 1` in Python).
fn numeric(v: &Value) -> Option<Num> {
    match v {
        Value::Bool(b) => Some(Num::Int(*b as i128)),
        Value::Number(n) => Some(number(n)),
        _ => None,
    }
}

fn num_cmp(a: Num, b: Num) -> Option<Ordering> {
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => Some(x.cmp(&y)),
        (Num::Int(x), Num::Float(y)) => (x as f64).partial_cmp(&y),
        (Num::Float(x), Num::Int(y)) => x.partial_cmp(&(y as f64)),
        (Num::Float(x), Num::Float(y)) => x.partial_cmp(&y),
    }
}

/// Python `a == b`.
pub fn py_eq(a: &Value, b: &Value) -> bool {
    if let (Some(x), Some(y)) = (numeric(a), numeric(b)) {
        return num_cmp(x, y) == Some(Ordering::Equal);
    }
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w)))
        }
        _ => false,
    }
}

/// Whether Python can use the value as a dictionary key.
pub fn hashable(v: &Value) -> bool {
    !matches!(v, Value::Array(_) | Value::Object(_))
}

/// Python `a < b` ordering, or `None` where Python raises `TypeError`.
pub fn py_cmp(a: &Value, b: &Value) -> Option<Ordering> {
    if let (Some(x), Some(y)) = (numeric(a), numeric(b)) {
        return num_cmp(x, y);
    }
    match (a, b) {
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Array(x), Value::Array(y)) => {
            for (p, q) in x.iter().zip(y) {
                if !py_eq(p, q) {
                    return py_cmp(p, q);
                }
            }
            Some(x.len().cmp(&y.len()))
        }
        _ => None,
    }
}

/// `str(value)` for the values an f-string URL can contain.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        // A list or dict renders as a repr that is never a valid host or port.
        other => format!("<{other}>"),
    }
}

/// How `json.dumps` writes a dictionary key that is not a string.
pub fn key_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// A Python `dict` keyed by JSON values: insertion order, `==` lookup,
/// replacing a value keeps the original key (as `d[1.0] = x` keeps `1`).
#[derive(Debug, Clone)]
pub struct PyDict<T> {
    entries: Vec<(Value, T)>,
}

impl<T> Default for PyDict<T> {
    fn default() -> Self {
        Self { entries: Vec::new() }
    }
}

impl<T> PyDict<T> {
    pub fn get(&self, key: &Value) -> Option<&T> {
        self.entries.iter().find(|(k, _)| py_eq(k, key)).map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &Value) -> Option<&mut T> {
        self.entries.iter_mut().find(|(k, _)| py_eq(k, key)).map(|(_, v)| v)
    }

    pub fn contains(&self, key: &Value) -> bool {
        self.get(key).is_some()
    }

    /// `d[key] = value`. The caller checks [`hashable`] first.
    pub fn insert(&mut self, key: Value, value: T) {
        match self.entries.iter_mut().find(|(k, _)| py_eq(k, &key)) {
            Some((_, v)) => *v = value,
            None => self.entries.push((key, value)),
        }
    }

    /// `d.pop(key, None)`.
    pub fn remove(&mut self, key: &Value) -> Option<T> {
        let i = self.entries.iter().position(|(k, _)| py_eq(k, key))?;
        Some(self.entries.remove(i).1)
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&Value, &T) -> bool) {
        self.entries.retain(|(k, v)| keep(k, v));
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Value, &T)> {
        self.entries.iter().map(|(k, v)| (k, v))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&Value, &mut T)> {
        self.entries.iter_mut().map(|(k, v)| (&*k, v))
    }

    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.entries.iter().map(|(_, v)| v)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn truthiness() {
        for v in [json!(null), json!(false), json!(0), json!(0.0), json!(""), json!([]), json!({})] {
            assert!(!truthy(&v), "{v}");
        }
        for v in [json!(true), json!(1), json!(-0.5), json!("x"), json!([0]), json!({"a": 1})] {
            assert!(truthy(&v), "{v}");
        }
    }

    #[test]
    fn equality_and_keys() {
        assert!(py_eq(&json!(1), &json!(1.0)));
        assert!(py_eq(&json!(true), &json!(1)));
        assert!(!py_eq(&json!("1"), &json!(1)));
        assert!(py_eq(&json!([1, "a"]), &json!([1.0, "a"])));
        let mut d = PyDict::default();
        d.insert(json!(1), "a");
        d.insert(json!(1.0), "b");
        assert_eq!(d.len(), 1);
        assert_eq!(d.iter().next().unwrap(), (&json!(1), &"b"));
        assert!(d.get(&json!("1")).is_none());
        assert!(!hashable(&json!([1])));
        assert_eq!(key_text(&json!(true)), "true");
        assert_eq!(key_text(&json!(null)), "null");
    }

    #[test]
    fn ordering() {
        assert_eq!(py_cmp(&json!(1), &json!(2.5)), Some(Ordering::Less));
        assert_eq!(py_cmp(&json!("b"), &json!("a")), Some(Ordering::Greater));
        assert_eq!(py_cmp(&json!(1), &json!("a")), None);
        assert_eq!(py_cmp(&json!(null), &json!(null)), None);
        assert_eq!(py_cmp(&json!([1, 2]), &json!([1, 3])), Some(Ordering::Less));
        assert_eq!(py_str(&json!(7380)), "7380");
        assert_eq!(py_str(&json!(null)), "None");
    }
}
