// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Timer projection of sdk/spec/proto/ozma/v1/{data,action}.proto.
use crate::{Action, Event};
use prost::Message;
use ring::rand::{SecureRandom, SystemRandom};

#[cfg(test)]
mod tests;

#[derive(Clone, Message)]
struct Definition {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(uint32, tag = "2")]
    version: u32,
    #[prost(message, repeated, tag = "6")]
    fields: Vec<Entry>,
    #[prost(message, repeated, tag = "7")]
    actions: Vec<Entry>,
}

// FieldDef and ActionDef share these first two fields.
#[derive(Clone, Message)]
struct Entry {
    #[prost(uint32, tag = "1")]
    id: u32,
    #[prost(string, tag = "2")]
    key: String,
}

fn lookup(table: &[Entry], key: &str) -> Option<u32> {
    let mut entries = table.iter().filter(|e| e.key == key);
    let id = entries.next()?.id;
    (id != 0 && entries.next().is_none() && table.iter().filter(|e| e.id == id).count() == 1)
        .then_some(id)
}

#[derive(Clone, Message)]
struct Update {
    #[prost(uint32, tag = "1")]
    version: u32,
    #[prost(message, repeated, tag = "2")]
    values: Vec<Field>,
    #[prost(uint64, tag = "3")]
    sequence: u64,
}

#[derive(Clone, Message)]
struct Field {
    #[prost(uint32, tag = "1")]
    id: u32,
    #[prost(oneof = "Value", tags = "3,5,6")]
    value: Option<Value>,
}

#[derive(Clone, prost::Oneof)]
enum Value {
    #[prost(uint64, tag = "3")]
    Unsigned(u64),
    #[prost(bool, tag = "5")]
    Flag(bool),
    #[prost(string, tag = "6")]
    Text(String),
}

#[derive(Clone, Message)]
struct Interaction {
    #[prost(uint64, tag = "1")]
    node_id: u64,
    #[prost(string, tag = "2")]
    target_id: String,
    #[prost(message, optional, tag = "7")]
    action: Option<Invoke>,
}

#[derive(Clone, Message)]
struct Invoke {
    #[prost(uint32, tag = "1")]
    action_id: u32,
    #[prost(uint64, tag = "3")]
    idempotency_key: u64,
    #[prost(bytes, tag = "4")]
    params_json: Vec<u8>,
}

fn remaining(text: &str) -> Option<u32> {
    let (m, s) = text.split_once(':')?;
    if m.len() < 2 || s.len() != 2 || !m.bytes().chain(s.bytes()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let seconds = s.parse::<u32>().ok()?;
    if seconds >= 60 {
        return None;
    }
    m.parse::<u32>().ok()?.checked_mul(60)?.checked_add(seconds)
}

#[derive(Default)]
pub(super) struct Display {
    definition: Option<Definition>,
    sequence: u64,
    revision: u64,
    running: bool,
    admitted: bool,
}

impl Display {
    // Err means discard this connection and obtain a fresh definition.
    pub(super) fn receive(&mut self, frame: &[u8]) -> Result<Option<Event>, ()> {
        match frame {
            [1, data @ ..] if self.definition.is_none() => {
                let def = Definition::decode(data).map_err(|_| ())?;
                if def.id != "room-timer" || def.version == 0 {
                    return Err(());
                }
                for key in ["start", "extend", "cancel"] {
                    lookup(&def.actions, key).ok_or(())?;
                }
                self.definition = Some(def);
                Ok(None)
            }
            [5, data @ ..] => {
                let def = self.definition.as_ref().ok_or(())?;
                let update = Update::decode(data).map_err(|_| ())?;
                if update.version != def.version
                    || Some(update.sequence) != self.sequence.checked_add(1)
                {
                    return Err(());
                }
                let get = |key| {
                    let id = lookup(&def.fields, key)?;
                    let mut matches = update.values.iter().filter(|v| v.id == id);
                    let value = matches.next()?.value.as_ref()?;
                    matches.next().is_none().then_some(value)
                };
                let (
                    Some(Value::Unsigned(revision)),
                    Some(Value::Flag(admitted)),
                    Some(Value::Text(status)),
                    Some(Value::Text(time)),
                ) = (
                    get("revision"),
                    get("input"),
                    get("status"),
                    get("remaining"),
                )
                else {
                    return Err(());
                };
                let seconds = remaining(time).ok_or(())?;
                if *revision < self.revision
                    || !matches!(
                        status.as_str(),
                        "Ready" | "Running" | "Cancelled" | "Expired"
                    )
                {
                    return Err(());
                }
                self.sequence = update.sequence;
                self.revision = *revision;
                self.running = status == "Running";
                self.admitted = *admitted;
                Ok(Some(Event::Timer {
                    status: status.clone(),
                    seconds,
                    admitted: *admitted,
                }))
            }
            _ => Err(()),
        }
    }

    pub(super) fn invoke(&self, action: Action) -> Option<Vec<u8>> {
        let def = self.definition.as_ref()?;
        if !self.admitted {
            return None;
        }
        let key = match action {
            Action::Start if !self.running => "start",
            Action::Extend if self.running => "extend",
            Action::Cancel if self.running => "cancel",
            _ => return None,
        };
        let action_id = lookup(&def.actions, key)?;
        let mut random = [0; 8];
        SystemRandom::new().fill(&mut random).ok()?;
        let invoke = Invoke {
            action_id,
            idempotency_key: u64::from_le_bytes(random).max(1),
            params_json: serde_json::json!({"version":def.version,"revision":self.revision})
                .to_string()
                .into_bytes(),
        };
        let mut frame = vec![7];
        Interaction {
            node_id: action_id.into(),
            target_id: def.id.clone(),
            action: Some(invoke),
        }
        .encode(&mut frame)
        .ok()?;
        Some(frame)
    }
}
