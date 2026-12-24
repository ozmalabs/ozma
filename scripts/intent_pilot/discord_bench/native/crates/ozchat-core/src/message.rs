//! Message record model and strict structural validation (mirrors shared/validate.mjs).
use crate::error::{CoreError, CoreResult, INVALID_MESSAGE, UNKNOWN_CHANNEL};
use crate::meta::{valid_channel_id, valid_message_id, Meta};
use serde_json::{Map, Value};

pub const MAX_TEXT: usize = 20000;
pub const MAX_SOURCE: usize = 12000;
pub const MAX_CODE_LINES: usize = 60;
pub const MAX_TS: i64 = 4_102_444_800_000;
pub const MAX_ATTACH_SIZE: i64 = 1_099_511_627_776;
pub const CODE_LANGS: &[&str] = &["js", "py", "rust", "sh", "json", "txt"];
pub const KINDS: &[&str] = &["plain", "markdown", "code", "embed", "attachment"];

const MSG_KEYS: &[&str] = &[
    "id",
    "channel",
    "ts",
    "author",
    "kind",
    "text",
    "code",
    "embed",
    "attachments",
    "reply_to",
    "reactions",
    "flags",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Plain,
    Markdown,
    Code,
    Embed,
    Attachment,
}

impl Kind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Kind::Plain => "plain",
            Kind::Markdown => "markdown",
            Kind::Code => "code",
            Kind::Embed => "embed",
            Kind::Attachment => "attachment",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeBlock {
    pub lang: String,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbedField {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Embed {
    pub title: String,
    pub description: Option<String>,
    pub fields: Option<Vec<EmbedField>>,
    pub footer: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub id: String,
    pub channel: String,
    pub ts: u64,
    pub author: String,
    pub kind: Kind,
    pub text: Option<String>,
    pub code: Option<CodeBlock>,
    pub embed: Option<Embed>,
    pub attachments: Option<Vec<Attachment>>,
    pub reply_to: Option<String>,
    /// Present reactions, sorted by UTF-16 code-unit order (JS Object.keys().sort()).
    pub reactions: Option<Vec<(String, u64)>>,
    pub edited: bool,
    pub pinned: bool,
}

#[inline]
pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

#[inline]
fn bad_ctrl(c: char) -> bool {
    let u = c as u32;
    (0x00..=0x08).contains(&u) || (0x0b..=0x1f).contains(&u) || u == 0x7f
}

pub fn value_as_int(v: &Value) -> Option<i64> {
    if let Some(i) = v.as_i64() {
        return Some(i);
    }
    if let Some(u) = v.as_u64() {
        return i64::try_from(u).ok();
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && f >= i64::MIN as f64 && f <= i64::MAX as f64 {
            return Some(f as i64);
        }
    }
    None
}

fn valid_mime(s: &str) -> bool {
    let (a, b) = match s.split_once('/') {
        Some(x) => x,
        None => return false,
    };
    !a.is_empty()
        && a.bytes().all(|c| c.is_ascii_lowercase())
        && !b.is_empty()
        && b.bytes().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'.' || c == b'+' || c == b'-'
        })
}

fn validate_text(
    v: &Value,
    where_: &str,
    max_len: usize,
    allow_empty: bool,
    allow_newline: bool,
) -> CoreResult<String> {
    let s = match v.as_str() {
        Some(s) => s,
        None => {
            return Err(CoreError::new(
                INVALID_MESSAGE,
                format!("{where_} must be a string"),
            ))
        }
    };
    if !allow_empty && s.is_empty() {
        return Err(CoreError::new(
            INVALID_MESSAGE,
            format!("{where_} must be non-empty"),
        ));
    }
    if utf16_len(s) > max_len {
        return Err(CoreError::new(
            INVALID_MESSAGE,
            format!("{where_} exceeds {max_len} chars"),
        ));
    }
    if s.chars().any(bad_ctrl) {
        return Err(CoreError::new(
            INVALID_MESSAGE,
            format!("{where_} contains forbidden control characters"),
        ));
    }
    if s.contains('\r') {
        return Err(CoreError::new(
            INVALID_MESSAGE,
            format!("{where_} contains CR"),
        ));
    }
    if !allow_newline && s.contains('\n') {
        return Err(CoreError::new(
            INVALID_MESSAGE,
            format!("{where_} must be a single line"),
        ));
    }
    Ok(s.to_string())
}

fn check_keys(obj: &Map<String, Value>, allowed: &[&str], where_: &str) -> CoreResult<()> {
    for k in obj.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(CoreError::new(
                INVALID_MESSAGE,
                format!("unexpected field \"{k}\" in {where_}"),
            ));
        }
    }
    Ok(())
}

fn as_object<'a>(
    v: Option<&'a Value>,
    where_: &str,
    msg: &str,
) -> CoreResult<&'a Map<String, Value>> {
    match v {
        Some(Value::Object(o)) => Ok(o),
        _ => Err(CoreError::new(
            INVALID_MESSAGE,
            format!("{msg} in {where_}"),
        )),
    }
}

/// Parse a JSON message record and validate it into a `Message`.
pub fn parse_message_json(text: &str, meta: &Meta) -> CoreResult<Message> {
    let v: Value = serde_json::from_str(text)
        .map_err(|e| CoreError::new(INVALID_MESSAGE, format!("invalid JSON: {e}")))?;
    parse_message_value(&v, meta)
}

pub fn parse_message_value(v: &Value, meta: &Meta) -> CoreResult<Message> {
    let obj = match v {
        Value::Object(o) => o,
        _ => return Err(CoreError::new(INVALID_MESSAGE, "message must be an object")),
    };
    check_keys(obj, MSG_KEYS, "message")?;

    let id = match obj.get("id").and_then(|v| v.as_str()) {
        Some(s) if valid_message_id(s) => s.to_string(),
        _ => return Err(CoreError::new(INVALID_MESSAGE, "invalid message id")),
    };
    let channel = match obj.get("channel").and_then(|v| v.as_str()) {
        Some(s) if valid_channel_id(s) => s.to_string(),
        _ => return Err(CoreError::new(INVALID_MESSAGE, "invalid channel")),
    };
    if !meta.channel_set.contains(&channel) {
        return Err(CoreError::new(
            UNKNOWN_CHANNEL,
            format!("unknown channel {channel}"),
        ));
    }
    let author = match obj.get("author").and_then(|v| v.as_str()) {
        Some(s) if meta.user_map.contains_key(s) => s.to_string(),
        Some(s) => {
            return Err(CoreError::new(
                INVALID_MESSAGE,
                format!("unknown author {s}"),
            ))
        }
        None => return Err(CoreError::new(INVALID_MESSAGE, "unknown author undefined")),
    };
    let ts = match obj.get("ts").and_then(value_as_int) {
        Some(t) if (0..=MAX_TS).contains(&t) => t as u64,
        _ => return Err(CoreError::new(INVALID_MESSAGE, "invalid ts")),
    };
    let kind_str = obj.get("kind").and_then(|v| v.as_str()).unwrap_or("");
    let kind = match kind_str {
        "plain" => Kind::Plain,
        "markdown" => Kind::Markdown,
        "code" => Kind::Code,
        "embed" => Kind::Embed,
        "attachment" => Kind::Attachment,
        other => {
            return Err(CoreError::new(
                INVALID_MESSAGE,
                format!("invalid kind {other}"),
            ))
        }
    };

    let has_text = obj.contains_key("text");
    let text = if has_text {
        let allow_empty = matches!(kind, Kind::Code | Kind::Embed | Kind::Attachment);
        Some(validate_text(
            obj.get("text").unwrap(),
            "text",
            MAX_TEXT,
            allow_empty,
            true,
        )?)
    } else {
        if matches!(kind, Kind::Plain | Kind::Markdown) {
            return Err(CoreError::new(
                INVALID_MESSAGE,
                format!("kind {} requires text", kind.as_str()),
            ));
        }
        None
    };

    let mut code = None;
    if kind == Kind::Code {
        let cobj = as_object(obj.get("code"), "message", "kind code requires code object")?;
        check_keys(cobj, &["lang", "source"], "code")?;
        let lang = match cobj.get("lang").and_then(|v| v.as_str()) {
            Some(l) if CODE_LANGS.contains(&l) => l.to_string(),
            Some(l) => {
                return Err(CoreError::new(
                    INVALID_MESSAGE,
                    format!("invalid code lang {l}"),
                ))
            }
            None => {
                return Err(CoreError::new(
                    INVALID_MESSAGE,
                    "invalid code lang undefined",
                ))
            }
        };
        let source = validate_text(
            cobj.get("source").unwrap_or(&Value::Null),
            "code.source",
            MAX_SOURCE,
            false,
            true,
        )?;
        let lines = source.split('\n').count();
        if lines > MAX_CODE_LINES {
            return Err(CoreError::new(
                INVALID_MESSAGE,
                format!("code block has {lines} lines (max {MAX_CODE_LINES})"),
            ));
        }
        code = Some(CodeBlock { lang, source });
    } else if obj.contains_key("code") {
        return Err(CoreError::new(
            INVALID_MESSAGE,
            "code object only allowed for kind code",
        ));
    }

    let mut embed = None;
    if kind == Kind::Embed {
        let eobj = as_object(
            obj.get("embed"),
            "message",
            "kind embed requires embed object",
        )?;
        check_keys(eobj, &["title", "description", "fields", "footer"], "embed")?;
        let title = validate_text(
            eobj.get("title").unwrap_or(&Value::Null),
            "embed.title",
            200,
            false,
            false,
        )?;
        let description = if eobj.contains_key("description") {
            Some(validate_text(
                eobj.get("description").unwrap(),
                "embed.description",
                2000,
                true,
                true,
            )?)
        } else {
            None
        };
        let fields = if eobj.contains_key("fields") {
            let arr = match eobj.get("fields").unwrap() {
                Value::Array(a) if a.len() <= 6 => a,
                _ => {
                    return Err(CoreError::new(
                        INVALID_MESSAGE,
                        "embed.fields must be an array of <= 6",
                    ))
                }
            };
            let mut out = Vec::with_capacity(arr.len());
            for f in arr {
                let fobj = match f {
                    Value::Object(o) => o,
                    _ => {
                        return Err(CoreError::new(
                            INVALID_MESSAGE,
                            "embed field must be an object",
                        ))
                    }
                };
                check_keys(fobj, &["name", "value"], "embed field")?;
                let name = validate_text(
                    fobj.get("name").unwrap_or(&Value::Null),
                    "embed field name",
                    80,
                    false,
                    false,
                )?;
                let value = validate_text(
                    fobj.get("value").unwrap_or(&Value::Null),
                    "embed field value",
                    500,
                    true,
                    true,
                )?;
                out.push(EmbedField { name, value });
            }
            Some(out)
        } else {
            None
        };
        let footer = if eobj.contains_key("footer") {
            Some(validate_text(
                eobj.get("footer").unwrap(),
                "embed.footer",
                200,
                true,
                false,
            )?)
        } else {
            None
        };
        embed = Some(Embed {
            title,
            description,
            fields,
            footer,
        });
    } else if obj.contains_key("embed") {
        return Err(CoreError::new(
            INVALID_MESSAGE,
            "embed object only allowed for kind embed",
        ));
    }

    let mut attachments = None;
    if obj.contains_key("attachments") {
        let arr = match obj.get("attachments").unwrap() {
            Value::Array(a) if !a.is_empty() && a.len() <= 3 => a,
            _ => {
                return Err(CoreError::new(
                    INVALID_MESSAGE,
                    "attachments must be 1..3 items",
                ))
            }
        };
        let mut out = Vec::with_capacity(arr.len());
        for a in arr {
            let aobj = match a {
                Value::Object(o) => o,
                _ => {
                    return Err(CoreError::new(
                        INVALID_MESSAGE,
                        "attachment must be an object",
                    ))
                }
            };
            check_keys(
                aobj,
                &["name", "mime", "size", "width", "height"],
                "attachment",
            )?;
            let name = validate_text(
                aobj.get("name").unwrap_or(&Value::Null),
                "attachment.name",
                120,
                false,
                false,
            )?;
            if name.contains('/') || name.contains('\\') {
                return Err(CoreError::new(
                    INVALID_MESSAGE,
                    "attachment name contains path separator",
                ));
            }
            let mime = match aobj.get("mime").and_then(|v| v.as_str()) {
                Some(m) if valid_mime(m) => m.to_string(),
                _ => return Err(CoreError::new(INVALID_MESSAGE, "invalid attachment mime")),
            };
            let size = match aobj.get("size").and_then(value_as_int) {
                Some(s) if (0..=MAX_ATTACH_SIZE).contains(&s) => s as u64,
                _ => return Err(CoreError::new(INVALID_MESSAGE, "invalid attachment size")),
            };
            let is_img = mime.starts_with("image/");
            let mut width = 0u32;
            let mut height = 0u32;
            if is_img {
                let w = aobj.get("width").and_then(value_as_int);
                let h = aobj.get("height").and_then(value_as_int);
                match (w, h) {
                    (Some(w), Some(h)) if (1..=20000).contains(&w) && (1..=20000).contains(&h) => {
                        width = w as u32;
                        height = h as u32;
                    }
                    _ => {
                        return Err(CoreError::new(
                            INVALID_MESSAGE,
                            "image attachment requires width/height",
                        ))
                    }
                }
            } else if aobj.contains_key("width") || aobj.contains_key("height") {
                return Err(CoreError::new(
                    INVALID_MESSAGE,
                    "non-image attachment must not have width/height",
                ));
            }
            out.push(Attachment {
                name,
                mime,
                size,
                width,
                height,
            });
        }
        attachments = Some(out);
    }
    if kind == Kind::Attachment && !obj.contains_key("attachments") {
        return Err(CoreError::new(
            INVALID_MESSAGE,
            "kind attachment requires attachments",
        ));
    }

    let mut reply_to = None;
    if obj.contains_key("reply_to") {
        let r = match obj.get("reply_to").and_then(|v| v.as_str()) {
            Some(s) if valid_message_id(s) => s.to_string(),
            _ => return Err(CoreError::new(INVALID_MESSAGE, "invalid reply_to")),
        };
        if r == id {
            return Err(CoreError::new(
                INVALID_MESSAGE,
                "message cannot reply to itself",
            ));
        }
        reply_to = Some(r);
    }

    let mut reactions = None;
    if obj.contains_key("reactions") {
        let robj = match obj.get("reactions").unwrap() {
            Value::Object(o) => o,
            _ => {
                return Err(CoreError::new(
                    INVALID_MESSAGE,
                    "reactions must be an object",
                ))
            }
        };
        if robj.is_empty() || robj.len() > 8 {
            return Err(CoreError::new(
                INVALID_MESSAGE,
                "reactions must have 1..8 entries",
            ));
        }
        let mut out: Vec<(String, u64)> = Vec::with_capacity(robj.len());
        for (k, v) in robj {
            let l = utf16_len(k);
            if l == 0 || l > 24 || k.chars().any(bad_ctrl) {
                return Err(CoreError::new(INVALID_MESSAGE, "invalid reaction key"));
            }
            let count = match value_as_int(v) {
                Some(c) if (1..=100000).contains(&c) => c as u64,
                _ => return Err(CoreError::new(INVALID_MESSAGE, "invalid reaction count")),
            };
            out.push((k.clone(), count));
        }
        // JS Array.prototype.sort default comparator orders by UTF-16 code units.
        out.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
        reactions = Some(out);
    }

    let mut edited = false;
    let mut pinned = false;
    if obj.contains_key("flags") {
        let fobj = match obj.get("flags").unwrap() {
            Value::Object(o) => o,
            _ => return Err(CoreError::new(INVALID_MESSAGE, "flags must be an object")),
        };
        check_keys(fobj, &["edited", "pinned"], "flags")?;
        if let Some(v) = fobj.get("edited") {
            match v {
                Value::Bool(b) => edited = *b,
                _ => {
                    return Err(CoreError::new(
                        INVALID_MESSAGE,
                        "flags.edited must be boolean",
                    ))
                }
            }
        }
        if let Some(v) = fobj.get("pinned") {
            match v {
                Value::Bool(b) => pinned = *b,
                _ => {
                    return Err(CoreError::new(
                        INVALID_MESSAGE,
                        "flags.pinned must be boolean",
                    ))
                }
            }
        }
    }

    Ok(Message {
        id,
        channel,
        ts,
        author,
        kind,
        text,
        code,
        embed,
        attachments,
        reply_to,
        reactions,
        edited,
        pinned,
    })
}
