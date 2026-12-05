// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded importer for CAN DBC files.
//!
//! A DBC file is a network description and signal mapping.  It does not say
//! which CAN adapter is safe to open, when a frame should be sent or received,
//! or how a device should be initialized.  Consequently this module returns a
//! distinct partial import document and deliberately has no conversion to
//! [`crate::DeviceSpec`].

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use thiserror::Error;

pub const DBC_IMPORT_VERSION: u32 = 1;
pub const MAX_DBC_BYTES: usize = 1_048_576;
const MAX_LINES: usize = 100_000;
const MAX_LINE_BYTES: usize = 64 * 1024;
const MAX_NODES: usize = 1_024;
const MAX_MESSAGES: usize = 4_096;
const MAX_SIGNALS_PER_MESSAGE: usize = 1_024;
const MAX_VALUE_TABLES: usize = 16_384;
const MAX_VALUES_PER_TABLE: usize = 256;
const MAX_COMMENTS: usize = 16_384;

/// Return type for parsing DBC signal attributes (factor, offset, min, max, unit, receivers).
type SignalAttributesResult<E> = Result<
    (
        f64,
        f64,
        Option<f64>,
        Option<f64>,
        Option<String>,
        Vec<String>,
    ),
    E,
>;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PartialDbcImport {
    pub format: String,
    pub format_version: u32,
    pub status: ImportStatus,
    pub source: DbcSource,
    /// Network and protocol mapping only; this is not a [`crate::DeviceSpec`].
    pub device: DbcNetwork,
    pub completeness: Completeness,
    pub semantic_loss: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ImportStatus {
    Partial,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DbcSource {
    pub format: String,
    pub locator: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Completeness {
    /// Always false: DBC alone cannot authorize or implement a device driver.
    pub executable: bool,
    pub imported: Vec<String>,
    pub required_for_execution: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DbcNetwork {
    pub version: Option<String>,
    pub baudrate: Option<u32>,
    pub nodes: Vec<String>,
    pub messages: Vec<DbcMessage>,
    pub value_tables: Vec<DbcValueTable>,
    pub comments: Vec<DbcComment>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DbcMessage {
    pub id: u32,
    pub extended: bool,
    pub name: String,
    pub length: u16,
    pub transmitter: String,
    pub signals: Vec<DbcSignal>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DbcSignal {
    pub name: String,
    pub start_bit: u32,
    pub size_bits: u32,
    pub byte_order: DbcByteOrder,
    pub signed: bool,
    pub factor: f64,
    pub offset: f64,
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    pub unit: Option<String>,
    pub receivers: Vec<String>,
    /// Multiplexer syntax is retained for review, but is not interpreted as
    /// executable control flow.
    pub multiplexer: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DbcByteOrder {
    LittleEndian,
    BigEndian,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DbcValueTable {
    pub message_id: u32,
    pub signal: String,
    pub values: Vec<DbcValue>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DbcValue {
    pub value: i64,
    pub label: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DbcComment {
    /// A stable DBC target such as `BO_ 100` or `SG_ 100 Speed`.
    pub target: String,
    pub text: String,
}

#[derive(Debug, Error)]
pub enum DbcImportError {
    #[error("DBC input exceeds {MAX_DBC_BYTES} bytes")]
    TooLarge,
    #[error("invalid DBC at line {line}: {message}")]
    Invalid { line: usize, message: String },
}

impl PartialDbcImport {
    /// Parse a bounded DBC network description into a reviewable, non-runnable
    /// protocol mapping.  No `DeviceSpec` is produced by this API.
    pub fn parse(input: &str, locator: impl Into<String>) -> Result<Self, DbcImportError> {
        if input.len() > MAX_DBC_BYTES {
            return Err(DbcImportError::TooLarge);
        }
        let mut device = DbcNetwork::default();
        let mut semantic_loss = vec![
            "DBC describes CAN frames and signal mappings, not a physical CAN interface, allowlist, or adapter configuration.".to_owned(),
            "DBC does not define device initialization, sampling cadence, transmit scheduling, timeouts, retries, or failure behavior.".to_owned(),
            "DBC scaling and ranges are protocol metadata; they do not establish sensor calibration, safety limits, or an approved output schema.".to_owned(),
            "DBC alone cannot prove frame authenticity, freshness, counters, checksums, multiplexing policy, or hardware identity.".to_owned(),
        ];
        let mut unsupported = BTreeSet::new();
        let mut current_message: Option<usize> = None;
        let mut seen_message_ids = BTreeSet::new();
        let mut line_count = 0usize;

        for (line_number, raw_line) in input.lines().enumerate() {
            line_count += 1;
            if line_count > MAX_LINES {
                return Err(invalid(
                    line_number + 1,
                    format!("line count exceeds {MAX_LINES}"),
                ));
            }
            if raw_line.len() > MAX_LINE_BYTES {
                return Err(invalid(
                    line_number + 1,
                    format!("line exceeds {MAX_LINE_BYTES} bytes"),
                ));
            }
            let line = raw_line.trim().trim_end_matches(';').trim();
            if line.is_empty() || line.starts_with("//") {
                continue;
            }
            if line.starts_with("VERSION") {
                let rest = line.strip_prefix("VERSION").unwrap().trim();
                device.version = Some(parse_quoted(rest, line_number + 1)?);
                current_message = None;
            } else if line == "BS_:" || line.starts_with("BS_:") {
                let rest = line.strip_prefix("BS_:").unwrap().trim();
                if !rest.is_empty() {
                    let baudrate = parse_u32(
                        rest.split_whitespace().next().unwrap(),
                        line_number + 1,
                        "baudrate",
                    )?;
                    // `BS_: 0` is the DBC convention for an unspecified
                    // network bitrate, so retain it as absent metadata.
                    if baudrate != 0 {
                        device.baudrate = Some(baudrate);
                    }
                }
                current_message = None;
            } else if line.starts_with("BU_:") {
                let nodes = line.strip_prefix("BU_:").unwrap().split_whitespace();
                for node in nodes {
                    if device.nodes.len() >= MAX_NODES {
                        return Err(invalid(
                            line_number + 1,
                            format!("node count exceeds {MAX_NODES}"),
                        ));
                    }
                    if !device.nodes.iter().any(|existing| existing == node) {
                        device.nodes.push(node.to_owned());
                    }
                }
                current_message = None;
            } else if line.starts_with("BO_ ") {
                let rest = line.strip_prefix("BO_ ").unwrap();
                let (left, right) = rest
                    .split_once(':')
                    .ok_or_else(|| invalid(line_number + 1, "message is missing ':'"))?;
                let mut left_parts = left.split_whitespace();
                let raw_id = parse_u32(
                    left_parts
                        .next()
                        .ok_or_else(|| invalid(line_number + 1, "message is missing id"))?,
                    line_number + 1,
                    "message id",
                )?;
                let name = left_parts
                    .next()
                    .ok_or_else(|| invalid(line_number + 1, "message is missing name"))?;
                if left_parts.next().is_some() {
                    return Err(invalid(
                        line_number + 1,
                        "message name contains unsupported whitespace",
                    ));
                }
                let mut right_parts = right.split_whitespace();
                let length = parse_u16(
                    right_parts
                        .next()
                        .ok_or_else(|| invalid(line_number + 1, "message is missing length"))?,
                    line_number + 1,
                    "message length",
                )?;
                if length > 64 {
                    return Err(invalid(line_number + 1, "message length exceeds 64 bytes"));
                }
                let transmitter = right_parts.next().unwrap_or("").to_owned();
                if right_parts.next().is_some() {
                    return Err(invalid(
                        line_number + 1,
                        "message has unexpected trailing fields",
                    ));
                }
                let extended = raw_id > 0x7ff;
                let id = if raw_id & 0x8000_0000 != 0 {
                    raw_id & 0x1fff_ffff
                } else {
                    raw_id
                };
                if id > 0x1fff_ffff || (!extended && id > 0x7ff) {
                    return Err(invalid(
                        line_number + 1,
                        "message id is outside CAN identifier range",
                    ));
                }
                if !seen_message_ids.insert(id) {
                    return Err(invalid(
                        line_number + 1,
                        format!("duplicate message id {id}"),
                    ));
                }
                if device.messages.len() >= MAX_MESSAGES {
                    return Err(invalid(
                        line_number + 1,
                        format!("message count exceeds {MAX_MESSAGES}"),
                    ));
                }
                device.messages.push(DbcMessage {
                    id,
                    extended,
                    name: name.to_owned(),
                    length,
                    transmitter,
                    signals: Vec::new(),
                });
                current_message = Some(device.messages.len() - 1);
            } else if line.starts_with("SG_ ") {
                let message_index = current_message
                    .ok_or_else(|| invalid(line_number + 1, "signal appears outside a message"))?;
                let rest = line.strip_prefix("SG_ ").unwrap();
                let (left, right) = rest
                    .split_once(':')
                    .ok_or_else(|| invalid(line_number + 1, "signal is missing ':'"))?;
                let left_parts = left.split_whitespace().collect::<Vec<_>>();
                if left_parts.is_empty() {
                    return Err(invalid(line_number + 1, "signal is missing name"));
                }
                let name = left_parts[0];
                let multiplexer = if left_parts.len() > 1 {
                    Some(left_parts[1..].join(" "))
                } else {
                    None
                };
                if device.messages[message_index].signals.len() >= MAX_SIGNALS_PER_MESSAGE {
                    return Err(invalid(
                        line_number + 1,
                        format!("signal count exceeds {MAX_SIGNALS_PER_MESSAGE}"),
                    ));
                }
                let mut right_parts = right.split_whitespace();
                let descriptor = right_parts
                    .next()
                    .ok_or_else(|| invalid(line_number + 1, "signal is missing bit layout"))?;
                let (start, rest_descriptor) = descriptor
                    .split_once('|')
                    .ok_or_else(|| invalid(line_number + 1, "signal bit layout is missing '|'"))?;
                let (size, order_sign) = rest_descriptor
                    .split_once('@')
                    .ok_or_else(|| invalid(line_number + 1, "signal bit layout is missing '@'"))?;
                let start_bit = parse_u32(start, line_number + 1, "signal start bit")?;
                let size_bits = parse_u32(size, line_number + 1, "signal size")?;
                if size_bits == 0 || size_bits > 64 {
                    return Err(invalid(line_number + 1, "signal size must be 1..=64 bits"));
                }
                let mut order_sign_chars = order_sign.chars();
                let byte_order = match order_sign_chars.next() {
                    Some('1') => DbcByteOrder::LittleEndian,
                    Some('0') => DbcByteOrder::BigEndian,
                    _ => return Err(invalid(line_number + 1, "signal byte order must be 0 or 1")),
                };
                let signed = match order_sign_chars.next() {
                    Some('+') => false,
                    Some('-') => true,
                    _ => return Err(invalid(line_number + 1, "signal sign must be '+' or '-'")),
                };
                if order_sign_chars.next().is_some() {
                    return Err(invalid(
                        line_number + 1,
                        "signal bit layout has trailing data",
                    ));
                }
                let (factor, offset, minimum, maximum, unit, receivers) =
                    parse_signal_attributes(&mut right_parts, line_number + 1)?;
                if start_bit >= u32::from(device.messages[message_index].length) * 8 {
                    return Err(invalid(
                        line_number + 1,
                        "signal start bit is outside the message",
                    ));
                }
                if matches!(byte_order, DbcByteOrder::LittleEndian)
                    && start_bit.saturating_add(size_bits)
                        > u32::from(device.messages[message_index].length) * 8
                {
                    return Err(invalid(
                        line_number + 1,
                        "little-endian signal extends outside the message",
                    ));
                }
                if device.messages[message_index]
                    .signals
                    .iter()
                    .any(|signal| signal.name == name)
                {
                    return Err(invalid(line_number + 1, format!("duplicate signal {name}")));
                }
                device.messages[message_index].signals.push(DbcSignal {
                    name: name.to_owned(),
                    start_bit,
                    size_bits,
                    byte_order,
                    signed,
                    factor,
                    offset,
                    minimum,
                    maximum,
                    unit,
                    receivers,
                    multiplexer,
                });
                if device.messages[message_index]
                    .signals
                    .last()
                    .unwrap()
                    .multiplexer
                    .is_some()
                {
                    add_loss(
                        &mut semantic_loss,
                        &mut unsupported,
                        "signal multiplexing markers were retained as metadata but not interpreted",
                    );
                }
            } else if line.starts_with("VAL_ ") {
                let rest = line.strip_prefix("VAL_ ").unwrap();
                let mut prefix = rest
                    .splitn(3, char::is_whitespace)
                    .filter(|part| !part.is_empty());
                let message_id = parse_u32(
                    prefix.next().ok_or_else(|| {
                        invalid(line_number + 1, "value table is missing message id")
                    })?,
                    line_number + 1,
                    "value table message id",
                )?;
                let signal = prefix
                    .next()
                    .ok_or_else(|| invalid(line_number + 1, "value table is missing signal"))?
                    .to_owned();
                let values_text = prefix.next().unwrap_or("").trim();
                let values = parse_value_pairs(values_text, line_number + 1)?;
                if values.is_empty() {
                    return Err(invalid(line_number + 1, "value table has no values"));
                }
                if device.value_tables.len() >= MAX_VALUE_TABLES {
                    return Err(invalid(
                        line_number + 1,
                        format!("value table count exceeds {MAX_VALUE_TABLES}"),
                    ));
                }
                device.value_tables.push(DbcValueTable {
                    message_id,
                    signal,
                    values,
                });
            } else if line.starts_with("CM_ ") {
                if device.comments.len() >= MAX_COMMENTS {
                    return Err(invalid(
                        line_number + 1,
                        format!("comment count exceeds {MAX_COMMENTS}"),
                    ));
                }
                let rest = line.strip_prefix("CM_ ").unwrap();
                let (target, text) = parse_comment(rest, line_number + 1)?;
                device.comments.push(DbcComment { target, text });
            } else if line.starts_with("NS_")
                || line.starts_with("BA_")
                || line.starts_with("SIG_")
                || line.starts_with("SGTYPE_")
                || line.starts_with("EV_")
                || line.starts_with("ENVVAR_")
                || line.starts_with("VAL_TABLE_")
                || line.starts_with("BU_ ")
                || line.starts_with("BO_TX_BU_")
                || line.starts_with("SIG_GROUP_")
            {
                let feature = line
                    .split_whitespace()
                    .next()
                    .unwrap_or("unsupported DBC statement");
                add_loss(
                    &mut semantic_loss,
                    &mut unsupported,
                    &format!("{feature} declarations were detected but not imported"),
                );
                current_message = None;
            } else {
                let feature = line.split_whitespace().next().unwrap_or("unknown");
                add_loss(
                    &mut semantic_loss,
                    &mut unsupported,
                    &format!("unsupported DBC statement `{feature}` was detected"),
                );
                current_message = None;
            }
        }

        if device.messages.is_empty() {
            return Err(invalid(1, "document contains no messages"));
        }
        Ok(Self {
            format: "ozma-device-partial-import".into(),
            format_version: DBC_IMPORT_VERSION,
            status: ImportStatus::Partial,
            source: DbcSource { format: "DBC".into(), locator: locator.into() },
            device,
            completeness: Completeness {
                executable: false,
                imported: vec![
                    "DBC version and network baudrate metadata".into(),
                    "node names, CAN message identifiers, extended-ID markers, DLCs, and transmitters".into(),
                    "signal bit positions, widths, byte order, signedness, scaling, ranges, units, and receivers".into(),
                    "value tables and comments".into(),
                ],
                required_for_execution: vec![
                    "operator-approved physical CAN bus binding, identifier allowlist, bitrate, and rate limits".into(),
                    "device-specific initialization, receive scheduling, timeouts, retries, and failure behavior".into(),
                    "reviewed integrity, freshness, multiplexing, counter, and checksum handling".into(),
                    "approved output schema, calibration, units, safety limits, and provenance".into(),
                ],
            },
            semantic_loss,
        })
    }
}

fn invalid(line: usize, message: impl Into<String>) -> DbcImportError {
    DbcImportError::Invalid {
        line,
        message: message.into(),
    }
}

fn add_loss(losses: &mut Vec<String>, seen: &mut BTreeSet<String>, message: &str) {
    if seen.insert(message.to_owned()) {
        losses.push(message.to_owned());
    }
}

fn parse_u32(value: &str, line: usize, field: &str) -> Result<u32, DbcImportError> {
    let value = value.trim();
    let parsed = if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16)
            .ok()
            .and_then(|value| u32::try_from(value).ok())
    } else {
        value.parse().ok()
    };
    parsed.ok_or_else(|| invalid(line, format!("invalid {field} `{value}`")))
}

fn parse_u16(value: &str, line: usize, field: &str) -> Result<u16, DbcImportError> {
    let parsed = parse_u32(value, line, field)?;
    u16::try_from(parsed).map_err(|_| invalid(line, format!("{field} is too large")))
}

fn parse_f64(value: &str, line: usize, field: &str) -> Result<f64, DbcImportError> {
    let value = value
        .trim()
        .parse::<f64>()
        .map_err(|_| invalid(line, format!("invalid {field} `{value}`")))?;
    if !value.is_finite() {
        return Err(invalid(line, format!("{field} must be finite")));
    }
    Ok(value)
}

fn parse_quoted(value: &str, line: usize) -> Result<String, DbcImportError> {
    let value = value.trim();
    if !value.starts_with('"') {
        return Err(invalid(line, "expected quoted string"));
    }
    let (text, consumed) = scan_quoted(value, line)?;
    if !value[consumed..].trim().is_empty() {
        return Err(invalid(line, "unexpected data after quoted string"));
    }
    Ok(text)
}

fn scan_quoted(value: &str, line: usize) -> Result<(String, usize), DbcImportError> {
    let mut escaped = false;
    let mut text = String::new();
    for (index, character) in value[1..].char_indices() {
        let absolute = index + 1;
        if escaped {
            text.push(match character {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                other => other,
            });
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == '"' {
            return Ok((text, absolute + character.len_utf8()));
        } else {
            text.push(character);
        }
    }
    Err(invalid(line, "unterminated quoted string"))
}

fn parse_signal_attributes<'a>(
    parts: &mut impl Iterator<Item = &'a str>,
    line: usize,
) -> SignalAttributesResult<DbcImportError> {
    let scaling = parts
        .next()
        .ok_or_else(|| invalid(line, "signal is missing scaling"))?;
    let scaling = scaling
        .strip_prefix('(')
        .and_then(|value| value.strip_suffix(')'))
        .ok_or_else(|| invalid(line, "signal scaling must be `(factor,offset)`"))?;
    let (factor, offset) = scaling
        .split_once(',')
        .ok_or_else(|| invalid(line, "signal scaling is missing comma"))?;
    let factor = parse_f64(factor, line, "signal factor")?;
    let offset = parse_f64(offset, line, "signal offset")?;
    let range = parts
        .next()
        .ok_or_else(|| invalid(line, "signal is missing range"))?;
    let range = range
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .ok_or_else(|| invalid(line, "signal range must be `[min|max]`"))?;
    let (minimum, maximum) = range
        .split_once('|')
        .ok_or_else(|| invalid(line, "signal range is missing pipe"))?;
    let minimum = Some(parse_f64(minimum, line, "signal minimum")?);
    let maximum = Some(parse_f64(maximum, line, "signal maximum")?);
    let mut unit_token = parts
        .next()
        .ok_or_else(|| invalid(line, "signal is missing unit"))?
        .to_owned();
    while !quoted_string_is_closed(&unit_token) {
        let next = parts
            .next()
            .ok_or_else(|| invalid(line, "unterminated signal unit"))?;
        unit_token.push(' ');
        unit_token.push_str(next);
    }
    let unit = Some(parse_quoted(&unit_token, line)?);
    let receivers = parts.map(ToOwned::to_owned).collect::<Vec<_>>();
    Ok((factor, offset, minimum, maximum, unit, receivers))
}

fn quoted_string_is_closed(value: &str) -> bool {
    let mut escaped = false;
    for character in value.chars().skip(1) {
        if escaped {
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == '"' {
            return true;
        }
    }
    false
}

fn parse_value_pairs(value: &str, line: usize) -> Result<Vec<DbcValue>, DbcImportError> {
    let mut rest = value.trim();
    let mut values = Vec::new();
    while !rest.is_empty() {
        if values.len() >= MAX_VALUES_PER_TABLE {
            return Err(invalid(
                line,
                format!("value count exceeds {MAX_VALUES_PER_TABLE}"),
            ));
        }
        let (number, remaining) = rest
            .split_once(char::is_whitespace)
            .ok_or_else(|| invalid(line, "value table is missing label"))?;
        let number = number
            .parse::<i64>()
            .map_err(|_| invalid(line, format!("invalid value `{number}`")))?;
        rest = remaining.trim_start();
        let (label, consumed) = scan_quoted(rest, line)?;
        values.push(DbcValue {
            value: number,
            label,
        });
        rest = rest[consumed..].trim_start();
    }
    Ok(values)
}

fn parse_comment(value: &str, line: usize) -> Result<(String, String), DbcImportError> {
    let value = value.trim();
    if value.starts_with('"') {
        let text = parse_quoted(value, line)?;
        return Ok(("network".into(), text));
    }
    let quote = value
        .find('"')
        .ok_or_else(|| invalid(line, "comment is missing quoted text"))?;
    let target = value[..quote].trim();
    if target.is_empty() {
        return Err(invalid(line, "comment is missing target"));
    }
    let text = parse_quoted(value[quote..].trim_start(), line)?;
    Ok((target.to_owned(), text))
}
