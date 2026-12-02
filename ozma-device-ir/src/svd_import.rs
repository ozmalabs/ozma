// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded partial importer for CMSIS-SVD register maps.
//!
//! SVD describes peripheral register layout, not a device's complete bus
//! protocol or calibration. This importer therefore returns a distinct
//! partial-import document, never an executable `DeviceSpec`.

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;

pub const SVD_IMPORT_VERSION: u32 = 1;
pub const MAX_SVD_BYTES: usize = 1_048_576;
const MAX_XML_EVENTS: usize = 100_000;
const MAX_XML_DEPTH: usize = 64;
const MAX_PERIPHERALS: usize = 256;
const MAX_REGISTERS_PER_PERIPHERAL: usize = 4096;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PartialSvdImport {
    pub format: String,
    pub format_version: u32,
    pub status: ImportStatus,
    pub source: SvdSource,
    pub device: SvdDevice,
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
pub struct SvdSource {
    pub format: String,
    pub locator: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Completeness {
    /// False for every SVD-only import. SVD has no transaction sequencing or
    /// calibration semantics from which a runnable device driver can be built.
    pub executable: bool,
    pub imported: Vec<String>,
    pub required_for_execution: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SvdDevice {
    pub name: String,
    pub version: Option<String>,
    pub description: Option<String>,
    pub address_unit_bits: Option<u32>,
    pub width_bits: Option<u32>,
    pub peripherals: Vec<SvdPeripheral>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SvdPeripheral {
    pub name: String,
    pub description: Option<String>,
    pub base_address: Option<u64>,
    pub registers: Vec<SvdRegister>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SvdRegister {
    pub name: String,
    pub description: Option<String>,
    pub address_offset: Option<u64>,
    pub size_bits: Option<u32>,
    pub access: Option<String>,
    pub reset_value: Option<u64>,
    pub fields: Vec<SvdField>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SvdField {
    pub name: String,
    pub description: Option<String>,
    pub bit_offset: Option<u32>,
    pub bit_width: Option<u32>,
    pub access: Option<String>,
}

#[derive(Debug, Error)]
pub enum SvdImportError {
    #[error("SVD input exceeds {MAX_SVD_BYTES} bytes")]
    TooLarge,
    #[error("invalid CMSIS-SVD XML: {0}")]
    Xml(String),
    #[error("unsupported or malformed CMSIS-SVD: {0}")]
    Invalid(String),
}

impl PartialSvdImport {
    /// Import a CMSIS-SVD XML document into a bounded, explicitly non-runnable
    /// register-map intermediate representation.
    pub fn parse(xml: &str, locator: impl Into<String>) -> Result<Self, SvdImportError> {
        if xml.len() > MAX_SVD_BYTES {
            return Err(SvdImportError::TooLarge);
        }
        let mut reader = Reader::from_str(xml);
        reader.config_mut().trim_text(true);
        let mut stack: Vec<String> = Vec::new();
        let mut device = SvdDevice::default();
        let mut peripheral_index: Option<usize> = None;
        let mut register_index: Option<usize> = None;
        let mut field_index: Option<usize> = None;
        let mut event_count = 0usize;
        let mut skip_vendor_depth = 0usize;
        let mut semantic_loss = vec![
            "SVD register maps do not specify bus transactions, reset sequencing, polling, retries, or timing; define these from a protocol datasheet before execution.".to_owned(),
            "SVD does not specify sensor calibration, physical unit conversion, output sampling cadence, or capability publication.".to_owned(),
        ];
        let mut has_derived = false;
        let mut has_dimensional = false;
        let mut has_enumerations = false;
        let mut has_interrupts = false;
        let mut has_unmapped_semantics = false;

        loop {
            event_count += 1;
            if event_count > MAX_XML_EVENTS {
                return Err(SvdImportError::Invalid(format!(
                    "XML event count exceeds {MAX_XML_EVENTS}"
                )));
            }
            let event = reader
                .read_event()
                .map_err(|error| SvdImportError::Xml(error.to_string()))?;
            match event {
                Event::Start(element) => {
                    let tag = local_name(&element).to_owned();
                    if skip_vendor_depth > 0 {
                        skip_vendor_depth += 1;
                        continue;
                    }
                    if tag == "vendorExtensions" {
                        skip_vendor_depth = 1;
                        semantic_loss.push("vendorExtensions subtree was skipped.".into());
                        continue;
                    }
                    if stack.len() >= MAX_XML_DEPTH {
                        return Err(SvdImportError::Invalid(format!(
                            "XML nesting exceeds {MAX_XML_DEPTH}"
                        )));
                    }
                    note_attributes(
                        &element,
                        reader.decoder(),
                        &mut has_derived,
                        &mut has_dimensional,
                    )?;
                    if tag == "peripheral" {
                        if device.peripherals.len() >= MAX_PERIPHERALS {
                            return Err(SvdImportError::Invalid(format!(
                                "peripheral count exceeds {MAX_PERIPHERALS}"
                            )));
                        }
                        device.peripherals.push(SvdPeripheral::default());
                        peripheral_index = Some(device.peripherals.len() - 1);
                        register_index = None;
                        field_index = None;
                    } else if tag == "register" && in_path(&stack, "registers") {
                        let pi = peripheral_index.ok_or_else(|| {
                            SvdImportError::Invalid("register appeared outside peripheral".into())
                        })?;
                        let registers = &mut device.peripherals[pi].registers;
                        if registers.len() >= MAX_REGISTERS_PER_PERIPHERAL {
                            return Err(SvdImportError::Invalid(format!(
                                "register count exceeds {MAX_REGISTERS_PER_PERIPHERAL} in peripheral {}",
                                device.peripherals[pi].name
                            )));
                        }
                        registers.push(SvdRegister::default());
                        register_index = Some(registers.len() - 1);
                        field_index = None;
                    } else if tag == "field" && in_path(&stack, "fields") {
                        let (pi, ri) = current_register(peripheral_index, register_index)?;
                        device.peripherals[pi].registers[ri]
                            .fields
                            .push(SvdField::default());
                        field_index = Some(device.peripherals[pi].registers[ri].fields.len() - 1);
                    } else if tag == "enumeratedValues" {
                        has_enumerations = true;
                    } else if tag == "interrupt" {
                        has_interrupts = true;
                    } else if matches!(tag.as_str(), "dim" | "dimIncrement" | "dimIndex") {
                        has_dimensional = true;
                    } else if matches!(
                        tag.as_str(),
                        "registerProperties"
                            | "addressBlock"
                            | "cluster"
                            | "alternateRegister"
                            | "modifiedWriteValues"
                            | "readAction"
                            | "writeConstraint"
                            | "protection"
                    ) {
                        has_unmapped_semantics = true;
                    }
                    stack.push(tag);
                }
                Event::Empty(element) => {
                    if skip_vendor_depth > 0 {
                        continue;
                    }
                    let tag = local_name(&element).to_owned();
                    if tag == "vendorExtensions" {
                        semantic_loss.push("vendorExtensions subtree was skipped.".into());
                        continue;
                    }
                    note_attributes(
                        &element,
                        reader.decoder(),
                        &mut has_derived,
                        &mut has_dimensional,
                    )?;
                    if tag == "enumeratedValues" {
                        has_enumerations = true;
                    } else if tag == "interrupt" {
                        has_interrupts = true;
                    } else if matches!(tag.as_str(), "dim" | "dimIncrement" | "dimIndex") {
                        has_dimensional = true;
                    } else if matches!(
                        tag.as_str(),
                        "registerProperties"
                            | "addressBlock"
                            | "cluster"
                            | "alternateRegister"
                            | "modifiedWriteValues"
                            | "readAction"
                            | "writeConstraint"
                            | "protection"
                    ) {
                        has_unmapped_semantics = true;
                    }
                }
                Event::Text(text) if skip_vendor_depth == 0 => {
                    let value = text
                        .decode()
                        .map_err(|error| SvdImportError::Xml(error.to_string()))?;
                    let value = quick_xml::escape::unescape(&value)
                        .map_err(|error| SvdImportError::Xml(error.to_string()))?;
                    apply_text(
                        &stack,
                        value.trim(),
                        &mut device,
                        peripheral_index,
                        register_index,
                        field_index,
                    )?;
                }
                Event::End(element) => {
                    let tag = std::str::from_utf8(element.local_name().as_ref())
                        .map_err(|error| SvdImportError::Xml(error.to_string()))?
                        .to_owned();
                    if skip_vendor_depth > 0 {
                        skip_vendor_depth -= 1;
                        continue;
                    }
                    if tag == "field" {
                        field_index = None;
                    } else if tag == "register" {
                        register_index = None;
                        field_index = None;
                    } else if tag == "peripheral" {
                        peripheral_index = None;
                        register_index = None;
                        field_index = None;
                    }
                    if stack.pop().as_deref() != Some(tag.as_str()) {
                        return Err(SvdImportError::Xml(format!("mismatched closing tag {tag}")));
                    }
                }
                Event::Eof => break,
                Event::Decl(_)
                | Event::Comment(_)
                | Event::CData(_)
                | Event::PI(_)
                | Event::DocType(_) => {}
                Event::Text(_) | Event::GeneralRef(_) => {}
            }
        }
        if device.name.is_empty() {
            return Err(SvdImportError::Invalid("missing device/name".into()));
        }
        if device.peripherals.is_empty() {
            return Err(SvdImportError::Invalid(
                "document contains no peripherals".into(),
            ));
        }
        if has_derived {
            semantic_loss.push("derivedFrom references were not resolved; derived register/peripheral content may be absent.".into());
        }
        if has_dimensional {
            semantic_loss.push(
                "register/field arrays using dim/dimIncrement/dimIndex were not expanded.".into(),
            );
        }
        if has_enumerations {
            semantic_loss.push("enumeratedValues were detected but not imported; enumerated field meanings need review.".into());
        }
        if has_interrupts {
            semantic_loss.push("interrupt declarations were detected but not imported.".into());
        }
        if has_unmapped_semantics {
            semantic_loss.push("registerProperties defaults, addressBlock metadata, clusters, alternate registers, write constraints, read actions, and protection metadata were detected but not imported.".into());
        }
        Ok(Self {
            format: "ozma-device-partial-import".into(),
            format_version: SVD_IMPORT_VERSION,
            status: ImportStatus::Partial,
            source: SvdSource {
                format: "CMSIS-SVD".into(),
                locator: locator.into(),
            },
            device,
            completeness: Completeness {
                executable: false,
                imported: vec![
                    "device identity and address-unit/width metadata".into(),
                    "peripheral names, descriptions, and base addresses".into(),
                    "register names, offsets, widths, access modes, reset values, and simple fields".into(),
                ],
                required_for_execution: vec![
                    "physical bus binding and address/selection".into(),
                    "transaction sequences, timing, retries, and failure behavior from the protocol datasheet".into(),
                    "calibration/conversion expressions and output schema, where applicable".into(),
                    "operator-approved resource and rate limits".into(),
                    "human review of imported register semantics and source revision".into(),
                ],
            },
            semantic_loss,
        })
    }
}

fn local_name(element: &BytesStart<'_>) -> String {
    std::str::from_utf8(element.local_name().as_ref())
        .unwrap_or("")
        .to_owned()
}

fn in_path(stack: &[String], tag: &str) -> bool {
    stack.iter().any(|part| part == tag)
}

fn current_register(
    peripheral_index: Option<usize>,
    register_index: Option<usize>,
) -> Result<(usize, usize), SvdImportError> {
    match (peripheral_index, register_index) {
        (Some(pi), Some(ri)) => Ok((pi, ri)),
        _ => Err(SvdImportError::Invalid(
            "field appeared outside register".into(),
        )),
    }
}

fn apply_text(
    stack: &[String],
    value: &str,
    device: &mut SvdDevice,
    peripheral_index: Option<usize>,
    register_index: Option<usize>,
    field_index: Option<usize>,
) -> Result<(), SvdImportError> {
    let Some(tag) = stack.last().map(String::as_str) else {
        return Ok(());
    };
    let parent = stack
        .get(stack.len().saturating_sub(2))
        .map(String::as_str)
        .unwrap_or("");
    match (tag, parent) {
        ("name", "device") => device.name = value.into(),
        ("version", "device") => device.version = Some(value.into()),
        ("description", "device") => device.description = Some(value.into()),
        ("addressUnitBits", "device") => device.address_unit_bits = parse_num(value),
        ("width", "device") => device.width_bits = parse_num(value),
        ("name", "peripheral") => peripheral_mut(device, peripheral_index)?.name = value.into(),
        ("description", "peripheral") => {
            peripheral_mut(device, peripheral_index)?.description = Some(value.into())
        }
        ("baseAddress", "peripheral") => {
            peripheral_mut(device, peripheral_index)?.base_address = parse_num(value)
        }
        ("name", "register") => {
            register_mut(device, peripheral_index, register_index)?.name = value.into()
        }
        ("description", "register") => {
            register_mut(device, peripheral_index, register_index)?.description = Some(value.into())
        }
        ("addressOffset", "register") => {
            register_mut(device, peripheral_index, register_index)?.address_offset =
                parse_num(value)
        }
        ("size", "register") => {
            register_mut(device, peripheral_index, register_index)?.size_bits = parse_num(value)
        }
        ("access", "register") => {
            register_mut(device, peripheral_index, register_index)?.access = Some(value.into())
        }
        ("resetValue", "register") => {
            register_mut(device, peripheral_index, register_index)?.reset_value = parse_num(value)
        }
        ("name", "field") => {
            field_mut(device, peripheral_index, register_index, field_index)?.name = value.into()
        }
        ("description", "field") => {
            field_mut(device, peripheral_index, register_index, field_index)?.description =
                Some(value.into())
        }
        ("bitOffset", "field") => {
            field_mut(device, peripheral_index, register_index, field_index)?.bit_offset =
                parse_num(value)
        }
        ("bitWidth", "field") => {
            field_mut(device, peripheral_index, register_index, field_index)?.bit_width =
                parse_num(value)
        }
        ("lsb", "field") => {
            field_mut(device, peripheral_index, register_index, field_index)?.bit_offset =
                parse_num(value)
        }
        ("msb", "field") => {
            let lsb = field_mut(device, peripheral_index, register_index, field_index)?.bit_offset;
            if let (Some(lsb), Some(msb)) = (lsb, parse_num::<u32>(value)) {
                field_mut(device, peripheral_index, register_index, field_index)?.bit_width =
                    Some(msb.saturating_sub(lsb).saturating_add(1));
            }
        }
        ("access", "field") => {
            field_mut(device, peripheral_index, register_index, field_index)?.access =
                Some(value.into())
        }
        ("bitRange", "field") => {
            if let Some((msb, lsb)) = parse_bit_range(value) {
                let field = field_mut(device, peripheral_index, register_index, field_index)?;
                field.bit_offset = Some(lsb);
                field.bit_width = Some(msb.saturating_sub(lsb).saturating_add(1));
            }
        }
        _ => {}
    }
    Ok(())
}

fn peripheral_mut(
    device: &mut SvdDevice,
    index: Option<usize>,
) -> Result<&mut SvdPeripheral, SvdImportError> {
    index
        .and_then(|i| device.peripherals.get_mut(i))
        .ok_or_else(|| {
            SvdImportError::Invalid("peripheral child appeared outside peripheral".into())
        })
}
fn register_mut(
    device: &mut SvdDevice,
    pi: Option<usize>,
    ri: Option<usize>,
) -> Result<&mut SvdRegister, SvdImportError> {
    let (pi, ri) = current_register(pi, ri)?;
    device
        .peripherals
        .get_mut(pi)
        .and_then(|p| p.registers.get_mut(ri))
        .ok_or_else(|| SvdImportError::Invalid("register index is invalid".into()))
}
fn field_mut(
    device: &mut SvdDevice,
    pi: Option<usize>,
    ri: Option<usize>,
    fi: Option<usize>,
) -> Result<&mut SvdField, SvdImportError> {
    let (pi, ri) = current_register(pi, ri)?;
    fi.and_then(|fi| {
        device
            .peripherals
            .get_mut(pi)
            .and_then(|p| p.registers.get_mut(ri))
            .and_then(|r| r.fields.get_mut(fi))
    })
    .ok_or_else(|| SvdImportError::Invalid("field index is invalid".into()))
}
fn parse_num<T: std::str::FromStr>(value: &str) -> Option<T> {
    let value = value.trim();
    if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16)
            .ok()
            .and_then(|v| v.to_string().parse().ok())
    } else {
        value.parse().ok()
    }
}
fn parse_bit_range(value: &str) -> Option<(u32, u32)> {
    let value = value.trim().strip_prefix('[')?.strip_suffix(']')?;
    let (msb, lsb) = value.split_once(':')?;
    Some((msb.parse().ok()?, lsb.parse().ok()?))
}

fn note_attributes(
    element: &BytesStart<'_>,
    _decoder: quick_xml::encoding::Decoder,
    has_derived: &mut bool,
    has_dimensional: &mut bool,
) -> Result<(), SvdImportError> {
    for attribute in element.attributes().with_checks(false) {
        let attribute = attribute.map_err(|error| SvdImportError::Xml(error.to_string()))?;
        let local_key = attribute.key.local_name();
        let key = std::str::from_utf8(local_key.as_ref())
            .map_err(|error| SvdImportError::Xml(error.to_string()))?;
        if key == "derivedFrom" {
            *has_derived = true;
        }
        if matches!(key, "dim" | "dimIncrement" | "dimIndex") {
            *has_dimensional = true;
        }
    }
    Ok(())
}

impl fmt::Display for ImportStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Partial => f.write_str("partial"),
        }
    }
}
