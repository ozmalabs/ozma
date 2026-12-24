//! Auth/channel metadata tables (channels.json + users.json), parsed from JSON strings.
//! Pure Rust: callers supply the bytes (host reads files; wasm/tests pass strings).
use crate::error::{CoreError, CoreResult, INVALID_CHANNEL, INVALID_MESSAGE};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug)]
pub struct UserInfo {
    pub id: String,
    pub handle: String,
    pub bot: bool,
}

#[derive(Clone, Debug)]
pub struct Meta {
    pub channel_ids: Vec<String>,
    pub channel_set: HashSet<String>,
    pub channel_topics: HashMap<String, String>,
    pub users: Vec<UserInfo>,
    pub user_map: HashMap<String, UserInfo>,
}

pub fn valid_channel_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && b.iter()
            .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
}

pub fn valid_message_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 8
        && b.iter()
            .all(|&c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

pub fn valid_handle(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 20
        && b.iter().all(|&c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'.' || c == b'-'
        })
}

impl Meta {
    pub fn from_json_str(channels_json: &str, users_json: &str) -> CoreResult<Meta> {
        let channels: Value = serde_json::from_str(channels_json).map_err(|e| {
            CoreError::new(INVALID_MESSAGE, format!("cannot load channels.json: {e}"))
        })?;
        let users: Value = serde_json::from_str(users_json)
            .map_err(|e| CoreError::new(INVALID_MESSAGE, format!("cannot load users.json: {e}")))?;
        let ch_arr = match channels.as_array() {
            Some(a) if !a.is_empty() => a,
            _ => {
                return Err(CoreError::new(
                    INVALID_MESSAGE,
                    "channels.json must be a non-empty array",
                ))
            }
        };
        let us_arr = match users.as_array() {
            Some(a) if !a.is_empty() => a,
            _ => {
                return Err(CoreError::new(
                    INVALID_MESSAGE,
                    "users.json must be a non-empty array",
                ))
            }
        };
        let mut channel_ids = Vec::new();
        let mut channel_set = HashSet::new();
        let mut channel_topics = HashMap::new();
        for c in ch_arr {
            let obj = c
                .as_object()
                .ok_or_else(|| CoreError::new(INVALID_CHANNEL, "invalid channels.json entry"))?;
            let id = match obj.get("id").and_then(|v| v.as_str()) {
                Some(s) if valid_channel_id(s) => s.to_string(),
                _ => {
                    return Err(CoreError::new(
                        INVALID_CHANNEL,
                        "invalid channels.json entry",
                    ))
                }
            };
            if !channel_set.insert(id.clone()) {
                return Err(CoreError::new(
                    INVALID_CHANNEL,
                    format!("duplicate channel {id}"),
                ));
            }
            let topic = obj
                .get("topic")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            channel_topics.insert(id.clone(), topic);
            channel_ids.push(id);
        }
        let mut users = Vec::new();
        let mut user_map = HashMap::new();
        for u in us_arr {
            let obj = u
                .as_object()
                .ok_or_else(|| CoreError::new(INVALID_MESSAGE, "invalid users.json entry"))?;
            let id = match obj.get("id").and_then(|v| v.as_str()) {
                Some(s) if valid_message_id(s) => s.to_string(),
                _ => return Err(CoreError::new(INVALID_MESSAGE, "invalid users.json entry")),
            };
            let handle = match obj.get("handle").and_then(|v| v.as_str()) {
                Some(s) if valid_handle(s) => s.to_string(),
                _ => {
                    return Err(CoreError::new(
                        INVALID_MESSAGE,
                        format!("invalid handle for {id}"),
                    ))
                }
            };
            if user_map.contains_key(&id) {
                return Err(CoreError::new(
                    INVALID_MESSAGE,
                    format!("duplicate user {id}"),
                ));
            }
            let bot = matches!(obj.get("bot"), Some(Value::Bool(true)));
            let info = UserInfo {
                id: id.clone(),
                handle,
                bot,
            };
            user_map.insert(id, info.clone());
            users.push(info);
        }
        Ok(Meta {
            channel_ids,
            channel_set,
            channel_topics,
            users,
            user_map,
        })
    }
}
