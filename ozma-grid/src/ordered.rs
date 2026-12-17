// SPDX-License-Identifier: AGPL-3.0-only
//! JSON output in Python's key order.
//!
//! FastAPI renders `dict`s in insertion order. Responses and the state file
//! are built from [`J`], which keeps the order of `to_dict()`. Values that
//! came from a request body are [`serde_json::Value`]s; the workspace
//! builds serde_json with `preserve_order` and `arbitrary_precision`
//! (capability contract revision 4, JSON fidelity), so an object a client
//! sent inside a field comes back in the client's order with its integers
//! exact.

use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum J {
    V(Value),
    O(Vec<(String, J)>),
    A(Vec<J>),
}

impl J {
    pub fn obj(fields: Vec<(&str, J)>) -> Self {
        J::O(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("JSON values serialize")
    }
}

impl From<Value> for J {
    fn from(v: Value) -> Self {
        J::V(v)
    }
}

impl From<&Value> for J {
    fn from(v: &Value) -> Self {
        J::V(v.clone())
    }
}

impl Serialize for J {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            J::V(v) => v.serialize(s),
            J::O(fields) => {
                let mut m = s.serialize_map(Some(fields.len()))?;
                for (k, v) in fields {
                    m.serialize_entry(k, v)?;
                }
                m.end()
            }
            J::A(items) => {
                let mut q = s.serialize_seq(Some(items.len()))?;
                for v in items {
                    q.serialize_element(v)?;
                }
                q.end()
            }
        }
    }
}

/// A JSON object read with its keys in document order (values below the
/// first level are plain [`Value`]s). `None` for a value that is not an object.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OrderedObject(pub Option<Vec<(String, Value)>>);

impl<'de> serde::Deserialize<'de> for OrderedObject {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = OrderedObject;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<OrderedObject, A::Error> {
                let mut out: Vec<(String, Value)> = Vec::new();
                while let Some((k, v)) = map.next_entry::<String, Value>()? {
                    // Duplicate keys: the last value wins, at the first position (Python dict).
                    match out.iter_mut().find(|(e, _)| *e == k) {
                        Some(slot) => slot.1 = v,
                        None => out.push((k, v)),
                    }
                }
                Ok(OrderedObject(Some(out)))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<OrderedObject, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(OrderedObject(None))
            }
            fn visit_bool<E>(self, _: bool) -> Result<OrderedObject, E> {
                Ok(OrderedObject(None))
            }
            fn visit_i64<E>(self, _: i64) -> Result<OrderedObject, E> {
                Ok(OrderedObject(None))
            }
            fn visit_u64<E>(self, _: u64) -> Result<OrderedObject, E> {
                Ok(OrderedObject(None))
            }
            fn visit_f64<E>(self, _: f64) -> Result<OrderedObject, E> {
                Ok(OrderedObject(None))
            }
            fn visit_str<E>(self, _: &str) -> Result<OrderedObject, E> {
                Ok(OrderedObject(None))
            }
            fn visit_unit<E>(self) -> Result<OrderedObject, E> {
                Ok(OrderedObject(None))
            }
        }
        d.deserialize_any(V)
    }
}

/// The state file's three sections in document order.
#[derive(Debug, Default, serde::Deserialize)]
pub struct StateDoc {
    #[serde(default)]
    pub desks: Option<OrderedObject>,
    #[serde(default)]
    pub claims: Option<OrderedObject>,
    #[serde(default)]
    pub feeds: Option<OrderedObject>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_order() {
        let j = J::obj(vec![("z", json!(1).into()), ("a", J::A(vec![json!({"b": 2, "a": 1}).into()]))]);
        assert_eq!(String::from_utf8(j.to_bytes()).unwrap(), r#"{"z":1,"a":[{"b":2,"a":1}]}"#);
        // Request values keep their member order and exact integers.
        let v: Value = serde_json::from_str(r#"{"z":{"y":1,"b":2},"n":123456789012345678901234567890}"#).unwrap();
        assert_eq!(J::from(v).to_bytes(), br#"{"z":{"y":1,"b":2},"n":123456789012345678901234567890}"#);
        let doc: StateDoc = serde_json::from_str(r#"{"desks": {"z": {}, "a": {}, "z": {"x": 1}}, "feeds": []}"#).unwrap();
        let desks = doc.desks.unwrap().0.unwrap();
        assert_eq!(desks.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["z", "a"]);
        assert_eq!(desks[0].1, json!({"x": 1}));
        assert_eq!(doc.feeds.unwrap().0, None);
        assert!(doc.claims.is_none());
    }
}
