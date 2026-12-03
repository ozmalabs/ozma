// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded importer for register maps expressed in the DDSL ecosystem.
//!
//! DDSL descriptions are useful register/field input, but do not by
//! themselves describe a physical bus, device identity, timing, calibration,
//! or safety policy. The importer therefore emits a reviewable partial
//! document and never constructs an executable `DeviceSpec`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

pub const DDSL_IMPORT_VERSION: u32 = 1;
pub const MAX_DDSL_BYTES: usize = 1_048_576;
const MAX_REGISTERS: usize = 16_384;
const MAX_FIELDS: usize = 65_536;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PartialDdslImport {
    pub format: String,
    pub format_version: u32,
    pub status: ImportStatus,
    pub source: DdslSource,
    pub device: DdslDevice,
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
pub struct DdslSource {
    pub format: String,
    pub locator: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Completeness {
    pub executable: bool,
    pub imported: Vec<String>,
    pub required_for_execution: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DdslDevice {
    pub name: String,
    pub description: Option<String>,
    pub registers: Vec<DdslRegister>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DdslRegister {
    pub name: String,
    pub address: Option<u64>,
    pub width_bits: Option<u32>,
    pub access: Option<String>,
    pub reset_value: Option<u64>,
    pub fields: Vec<DdslField>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DdslField {
    pub name: String,
    pub bit_offset: Option<u32>,
    pub bit_width: Option<u32>,
    pub access: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Error)]
pub enum DdslImportError {
    #[error("DDSL input exceeds {MAX_DDSL_BYTES} bytes")]
    TooLarge,
    #[error("invalid DDSL JSON: {0}")]
    Json(String),
    #[error("unsupported or malformed DDSL: {0}")]
    Invalid(String),
}

impl PartialDdslImport {
    pub fn parse(input: &str, locator: impl Into<String>) -> Result<Self, DdslImportError> {
        if input.len() > MAX_DDSL_BYTES {
            return Err(DdslImportError::TooLarge);
        }
        let first = input
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with("///") && !line.starts_with("//"))
            .unwrap_or("");
        if first.starts_with("register ") || first.starts_with("fieldset ") {
            return parse_textual(input, locator.into());
        }
        let root: Value =
            serde_json::from_str(input).map_err(|e| DdslImportError::Json(e.to_string()))?;
        let object = root
            .as_object()
            .ok_or_else(|| DdslImportError::Invalid("root must be an object".into()))?;
        let name = string(object, &["name", "id", "device"])
            .ok_or_else(|| DdslImportError::Invalid("missing device name".into()))?;
        let description = string(object, &["description", "doc", "brief"]);
        let mut registers = Vec::new();
        collect_registers(&root, &mut registers)?;
        if registers.is_empty() {
            return Err(DdslImportError::Invalid("no registers found".into()));
        }
        let semantic_loss = vec![
            "DDSL register maps do not specify bus transactions, device identity checks, reset sequencing, polling, retries, or timing.".into(),
            "DDSL register metadata does not establish calibration equations, physical units, output schemas, or sampling cadence.".into(),
            "DDSL language/version-specific constraints, generated access policies, and target-language semantics require review before execution.".into(),
        ];
        Ok(Self {
            format: "ozma-device-partial-import".into(),
            format_version: DDSL_IMPORT_VERSION,
            status: ImportStatus::Partial,
            source: DdslSource {
                format: "ddsl-json".into(),
                locator: locator.into(),
            },
            device: DdslDevice {
                name,
                description,
                registers,
            },
            completeness: Completeness {
                executable: false,
                imported: vec![
                    "device name and description".into(),
                    "register names, addresses, widths, access, reset values, and fields".into(),
                ],
                required_for_execution: vec![
                    "physical bus binding and transaction sequences".into(),
                    "identity, timing, retry, and failure policy".into(),
                    "calibration, units, outputs, and safety review".into(),
                ],
            },
            semantic_loss,
        })
    }
}

fn parse_textual(input: &str, locator: String) -> Result<PartialDdslImport, DdslImportError> {
    let mut registers = Vec::new();
    let mut current: Option<DdslRegister> = None;
    let mut depth: i32 = 0;
    for (line_no, raw) in input.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("register ") {
            if current.is_some() {
                return Err(DdslImportError::Invalid(format!(
                    "nested register at line {}",
                    line_no + 1
                )));
            }
            let name = rest
                .split(|c: char| c == '{' || c == '[' || c.is_whitespace())
                .find(|s| !s.is_empty())
                .unwrap_or("");
            if name.is_empty() {
                return Err(DdslImportError::Invalid(format!(
                    "register missing name at line {}",
                    line_no + 1
                )));
            }
            current = Some(DdslRegister {
                name: name.into(),
                ..Default::default()
            });
            depth = line.matches('{').count() as i32 - line.matches('}').count() as i32;
            continue;
        }
        if let Some(reg) = current.as_mut() {
            if line.starts_with("address:") {
                reg.address = parse_token_number(line.split_once(':').unwrap().1);
            } else if line.starts_with("reset:") {
                reg.reset_value = parse_token_number(line.split_once(':').unwrap().1);
            } else if line.starts_with("access:") {
                reg.access = Some(trim_value(line.split_once(':').unwrap().1));
            } else if line.starts_with("size-bytes:") {
                reg.width_bits =
                    parse_token_number(line.split_once(':').unwrap().1).map(|v| (v as u32) * 8);
            } else if line.starts_with("field ") {
                let body = line
                    .trim_start_matches("field ")
                    .trim_end_matches(',')
                    .trim();
                let (head, _) = body.split_once("->").ok_or_else(|| {
                    DdslImportError::Invalid(format!("field missing type at line {}", line_no + 1))
                })?;
                let mut words = head.split_whitespace();
                let name = words.next().ok_or_else(|| {
                    DdslImportError::Invalid(format!("field missing name at line {}", line_no + 1))
                })?;
                let bits = words.next().ok_or_else(|| {
                    DdslImportError::Invalid(format!(
                        "field missing bit range at line {}",
                        line_no + 1
                    ))
                })?;
                let (msb, lsb) = bits.split_once(':').ok_or_else(|| {
                    DdslImportError::Invalid(format!("invalid field bits at line {}", line_no + 1))
                })?;
                let msb: u32 = msb.parse().map_err(|_| {
                    DdslImportError::Invalid(format!("invalid field bits at line {}", line_no + 1))
                })?;
                let lsb: u32 = lsb.parse().map_err(|_| {
                    DdslImportError::Invalid(format!("invalid field bits at line {}", line_no + 1))
                })?;
                if msb < lsb {
                    return Err(DdslImportError::Invalid(format!(
                        "field bits reversed at line {}",
                        line_no + 1
                    )));
                }
                reg.fields.push(DdslField {
                    name: name.into(),
                    bit_offset: Some(lsb),
                    bit_width: Some(msb - lsb + 1),
                    ..Default::default()
                });
            }
            depth += line.matches('{').count() as i32 - line.matches('}').count() as i32;
            if depth <= 0 {
                let done = current.take().unwrap();
                registers.push(done);
                if registers.len() > MAX_REGISTERS {
                    return Err(DdslImportError::Invalid(
                        "register count exceeds limit".into(),
                    ));
                }
            }
        }
    }
    if current.is_some() {
        return Err(DdslImportError::Invalid(
            "unterminated register block".into(),
        ));
    }
    if registers.is_empty() {
        return Err(DdslImportError::Invalid("no registers found".into()));
    }
    Ok(PartialDdslImport {
        format: "ozma-device-partial-import".into(), format_version: DDSL_IMPORT_VERSION, status: ImportStatus::Partial,
        source: DdslSource { format: "ddsl".into(), locator },
        device: DdslDevice { name: "ddsl-import".into(), description: Some("Imported DDSL register map".into()), registers },
        completeness: Completeness { executable: false, imported: vec!["register addresses, reset values, widths, and bit fields".into()], required_for_execution: vec!["physical bus binding and transaction sequences".into(), "identity, timing, calibration, units, outputs, and safety policy".into()] },
        semantic_loss: vec!["DDSL register declarations do not specify the target device bus, identity checks, transaction sequencing, timing, calibration, or output schema.".into(), "DDSL access and conversion types are retained only as register metadata; generated Rust semantics are not imported.".into()],
    })
}

fn trim_value(value: &str) -> String {
    value.trim().trim_end_matches(',').trim().to_owned()
}
fn parse_token_number(value: &str) -> Option<u64> {
    parse_number(trim_value(value).as_str())
}

fn string(object: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        object
            .get(*key)
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    })
}

fn collect_registers(value: &Value, out: &mut Vec<DdslRegister>) -> Result<(), DdslImportError> {
    if let Some(object) = value.as_object() {
        for key in ["registers", "regs"] {
            if let Some(items) = object.get(key).and_then(Value::as_array) {
                for item in items {
                    out.push(parse_register(item)?);
                    if out.len() > MAX_REGISTERS {
                        return Err(DdslImportError::Invalid(
                            "register count exceeds limit".into(),
                        ));
                    }
                }
            }
        }
        for key in ["peripherals", "blocks", "register_blocks"] {
            if let Some(items) = object.get(key).and_then(Value::as_array) {
                for item in items {
                    collect_registers(item, out)?;
                }
            }
        }
    }
    Ok(())
}

fn parse_register(value: &Value) -> Result<DdslRegister, DdslImportError> {
    let object = value
        .as_object()
        .ok_or_else(|| DdslImportError::Invalid("register must be an object".into()))?;
    let name = string(object, &["name", "id"])
        .ok_or_else(|| DdslImportError::Invalid("register missing name".into()))?;
    let address = number(object, &["address", "offset", "address_offset"]);
    let width_bits = number(object, &["width_bits", "width", "size"]).map(|v| v as u32);
    let fields_value = object.get("fields").or_else(|| object.get("bitfields"));
    let mut fields = Vec::new();
    if let Some(items) = fields_value.and_then(Value::as_array) {
        for item in items {
            fields.push(parse_field(item)?);
            if fields.len() > MAX_FIELDS {
                return Err(DdslImportError::Invalid("field count exceeds limit".into()));
            }
        }
    }
    Ok(DdslRegister {
        name,
        address,
        width_bits,
        access: string(object, &["access", "permissions"]),
        reset_value: number(object, &["reset", "reset_value"]),
        fields,
    })
}

fn parse_field(value: &Value) -> Result<DdslField, DdslImportError> {
    let object = value
        .as_object()
        .ok_or_else(|| DdslImportError::Invalid("field must be an object".into()))?;
    let name = string(object, &["name", "id"])
        .ok_or_else(|| DdslImportError::Invalid("field missing name".into()))?;
    let bit_offset = number(object, &["bit_offset", "offset", "lsb"]).map(|v| v as u32);
    let bit_width = number(object, &["bit_width", "width", "bits"]).map(|v| v as u32);
    Ok(DdslField {
        name,
        bit_offset,
        bit_width,
        access: string(object, &["access", "permissions"]),
        description: string(object, &["description", "doc"]),
    })
}

fn number(object: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| {
        object
            .get(*key)
            .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(parse_number)))
    })
}

fn parse_number(value: &str) -> Option<u64> {
    let value = value.trim();
    if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).ok()
    } else {
        value.parse().ok()
    }
}
