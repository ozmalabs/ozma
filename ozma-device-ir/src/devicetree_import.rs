// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded partial importer for Device Tree Source (DTS) files.
//!
//! DTS describes hardware topology and firmware-facing wiring.  It does not
//! describe the transaction protocol, calibration, or policy needed by an
//! Ozma device program.  This module therefore produces a separate report and
//! intentionally has no conversion to [`crate::DeviceSpec`].

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

pub const DEVICETREE_IMPORT_VERSION: u32 = 1;
pub const MAX_DEVICETREE_BYTES: usize = 1_048_576;
const MAX_TOKENS: usize = 250_000;
const MAX_NODES: usize = 8_192;
const MAX_PROPERTIES_PER_NODE: usize = 2_048;
const MAX_DEPTH: usize = 128;

/// A reviewable, non-executable Device Tree import report.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PartialDeviceTreeImport {
    pub format: String,
    pub format_version: u32,
    pub status: ImportStatus,
    pub source: DeviceTreeSource,
    pub device: DeviceTreeDocument,
    pub completeness: DeviceTreeCompleteness,
    pub semantic_loss: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ImportStatus {
    Partial,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeviceTreeSource {
    pub format: String,
    pub locator: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeviceTreeCompleteness {
    /// Always false: a DTS is topology/wiring metadata, not a runnable driver.
    pub executable: bool,
    pub imported: Vec<String>,
    pub required_for_execution: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeviceTreeDocument {
    pub model: Option<String>,
    pub compatible: Vec<String>,
    pub nodes: Vec<DeviceTreeNode>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeviceTreeNode {
    pub name: String,
    pub path: String,
    pub parent_path: Option<String>,
    pub label: Option<String>,
    pub unit_address: Option<String>,
    pub status: Option<String>,
    pub compatible: Vec<String>,
    pub reg: Vec<DeviceTreeReg>,
    /// The parent's address/size cell declarations used to decode `reg`.
    pub parent_address_cells: Option<u32>,
    pub parent_size_cells: Option<u32>,
    pub properties: Vec<DeviceTreeProperty>,
    pub references: Vec<DeviceTreeReference>,
    pub gpios: Vec<DeviceTreeSpecifier>,
    pub interrupts: Vec<DeviceTreeSpecifier>,
    pub supplies: Vec<DeviceTreeReference>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeviceTreeProperty {
    pub name: String,
    /// A bounded source-like rendering that retains syntax not understood by
    /// this importer (macros, byte arrays, and provider-specific cells).
    pub value: Option<String>,
    pub strings: Vec<String>,
    pub cells: Vec<String>,
    pub references: Vec<DeviceTreeReference>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeviceTreeReg {
    pub address: Option<u64>,
    pub size: Option<u64>,
    pub cells: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeviceTreeReference {
    pub property: String,
    pub target: String,
    pub resolved_path: Option<String>,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeviceTreeSpecifier {
    pub property: String,
    pub controller: String,
    pub resolved_controller_path: Option<String>,
    pub args: Vec<String>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DeviceTreeImportError {
    #[error("Device Tree input exceeds {MAX_DEVICETREE_BYTES} bytes")]
    TooLarge,
    #[error("invalid Device Tree source: {0}")]
    Invalid(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    String(String),
    Symbol(char),
}

impl PartialDeviceTreeImport {
    /// Parse bounded DTS into a reviewable intermediate representation.
    ///
    /// This parser deliberately accepts source syntax without evaluating C
    /// preprocessor macros or includes.  It never creates a `DeviceSpec` and
    /// never executes values found in the source.
    pub fn parse(input: &str, locator: impl Into<String>) -> Result<Self, DeviceTreeImportError> {
        if input.len() > MAX_DEVICETREE_BYTES {
            return Err(DeviceTreeImportError::TooLarge);
        }
        let tokens = lex(input)?;
        if tokens.len() > MAX_TOKENS {
            return Err(DeviceTreeImportError::Invalid(format!(
                "token count exceeds {MAX_TOKENS}"
            )));
        }
        let mut parser = Parser::new(tokens);
        let mut document = parser.parse_document()?;
        finalize_document(&mut document);

        if document.nodes.is_empty() {
            return Err(DeviceTreeImportError::Invalid(
                "document contains no root node".into(),
            ));
        }

        let mut semantic_loss = vec![
            "DTS describes topology and wiring, not bus transactions, register protocols, timing, retries, or failure behavior.".into(),
            "DTS does not establish sensor calibration, physical-unit conversion, sampling cadence, output schema, or capability policy.".into(),
            "Preprocessor includes/macros and provider-specific binding schemas were not evaluated; inspect the complete build input.".into(),
        ];
        if document.nodes.iter().any(|node| {
            node.properties
                .iter()
                .any(|property| !property.cells.is_empty())
        }) {
            semantic_loss.push(
                "Phandle argument cell meanings depend on provider bindings and were retained as metadata only.".into(),
            );
        }
        if document.nodes.iter().any(|node| !node.gpios.is_empty()) {
            semantic_loss.push(
                "GPIO controller polarity, pinmux, ownership, and sequencing semantics were not imported.".into(),
            );
        }
        if document
            .nodes
            .iter()
            .any(|node| !node.interrupts.is_empty())
        {
            semantic_loss.push(
                "Interrupt trigger, affinity, acknowledgement, and handler behavior were not imported.".into(),
            );
        }
        if document.nodes.iter().any(|node| !node.supplies.is_empty()) {
            semantic_loss.push(
                "Supply references do not define regulator authorization, voltage constraints, or power sequencing.".into(),
            );
        }

        Ok(Self {
            format: "ozma-device-partial-import".into(),
            format_version: DEVICETREE_IMPORT_VERSION,
            status: ImportStatus::Partial,
            source: DeviceTreeSource {
                format: "DTS".into(),
                locator: locator.into(),
            },
            device: document,
            completeness: DeviceTreeCompleteness {
                executable: false,
                imported: vec![
                    "node names, paths, labels, status, and compatible strings".into(),
                    "reg address/size cells using inherited address-cell metadata".into(),
                    "parent/child bus hierarchy and phandle references".into(),
                    "GPIO, interrupt, and supply specifier metadata where syntactically available".into(),
                    "uninterpreted source properties for review".into(),
                ],
                required_for_execution: vec![
                    "operator-approved physical bus binding, device address, and resource allowlist".into(),
                    "protocol transactions, initialization, polling, retries, timing, and failure behavior from a device datasheet/driver".into(),
                    "resolved phandle provider bindings, GPIO/interrupt semantics, and safe ownership".into(),
                    "supply voltage/power sequencing and hardware safety policy".into(),
                    "calibration/conversion expressions and an approved output schema".into(),
                    "human review of the complete preprocessed Device Tree and source revision".into(),
                ],
            },
            semantic_loss,
        })
    }
}

struct Parser {
    tokens: Vec<Token>,
    index: usize,
    depth: usize,
    nodes: Vec<DeviceTreeNode>,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            index: 0,
            depth: 0,
            nodes: Vec::new(),
        }
    }

    fn parse_document(&mut self) -> Result<DeviceTreeDocument, DeviceTreeImportError> {
        let mut document = DeviceTreeDocument::default();
        while self.index < self.tokens.len() {
            if self.peek_symbol('/') && self.peek_symbol_at(1, '{') {
                self.index += 1;
                self.parse_node("/", None, None)?;
                continue;
            }
            if self.peek_symbol('/') && self.peek_symbol_at(1, 'd') {
                self.skip_statement();
                continue;
            }
            // Directives and include fragments are retained as semantic loss,
            // but do not prevent the actual root from being found.
            self.skip_statement();
        }
        document.nodes = std::mem::take(&mut self.nodes);
        if let Some(root) = document.nodes.iter().find(|node| node.path == "/") {
            document.compatible = root.compatible.clone();
            document.model = root
                .properties
                .iter()
                .find(|property| property.name == "model")
                .and_then(|property| property.strings.first().cloned());
        }
        Ok(document)
    }

    fn parse_node(
        &mut self,
        name: &str,
        parent_path: Option<String>,
        label: Option<String>,
    ) -> Result<(), DeviceTreeImportError> {
        if self.depth >= MAX_DEPTH {
            return Err(DeviceTreeImportError::Invalid(format!(
                "node nesting exceeds {MAX_DEPTH}"
            )));
        }
        if self.nodes.len() >= MAX_NODES {
            return Err(DeviceTreeImportError::Invalid(format!(
                "node count exceeds {MAX_NODES}"
            )));
        }
        let path = if name == "/" {
            "/".into()
        } else {
            let parent = parent_path.as_deref().unwrap_or("/");
            if parent == "/" {
                format!("/{name}")
            } else {
                format!("{parent}/{name}")
            }
        };
        self.expect_symbol('{')?;
        let node_index = self.nodes.len();
        self.nodes.push(DeviceTreeNode {
            name: name.into(),
            path: path.clone(),
            parent_path,
            label,
            unit_address: name.split_once('@').map(|(_, address)| address.to_owned()),
            ..Default::default()
        });
        self.depth += 1;
        loop {
            if self.index >= self.tokens.len() {
                return Err(DeviceTreeImportError::Invalid(format!(
                    "node {path} is missing closing brace"
                )));
            }
            if self.peek_symbol('}') {
                self.index += 1;
                break;
            }
            self.parse_member(node_index)?;
        }
        self.depth -= 1;
        Ok(())
    }

    fn parse_member(&mut self, node_index: usize) -> Result<(), DeviceTreeImportError> {
        // Labels can prefix either a child node or a property.
        let mut label = None;
        if let Some(Token::Word(value)) = self.tokens.get(self.index) {
            if self.peek_symbol_at(1, ':') {
                label = Some(value.clone());
                self.index += 2;
            }
        }
        let header_start = self.index;
        let mut cursor = self.index;
        while cursor < self.tokens.len()
            && !matches!(
                self.tokens[cursor],
                Token::Symbol('{') | Token::Symbol('=') | Token::Symbol(';')
            )
        {
            cursor += 1;
        }
        if cursor == self.tokens.len() {
            return Err(DeviceTreeImportError::Invalid(
                "unterminated node/property declaration".into(),
            ));
        }
        let name = token_text(&self.tokens[header_start..cursor])
            .trim()
            .to_owned();
        if name.is_empty() {
            self.skip_statement();
            return Ok(());
        }
        match self.tokens[cursor] {
            Token::Symbol('{') => {
                self.index = cursor;
                let parent = self.nodes[node_index].path.clone();
                self.parse_node(&name, Some(parent), label)
            }
            Token::Symbol('=') => {
                self.index = cursor + 1;
                let value_start = self.index;
                let mut angle = 0usize;
                let mut square = 0usize;
                while self.index < self.tokens.len() {
                    match self.tokens[self.index] {
                        Token::Symbol('<') => angle += 1,
                        Token::Symbol('>') => angle = angle.saturating_sub(1),
                        Token::Symbol('[') => square += 1,
                        Token::Symbol(']') => square = square.saturating_sub(1),
                        Token::Symbol(';') if angle == 0 && square == 0 => break,
                        _ => {}
                    }
                    self.index += 1;
                }
                if self.index == self.tokens.len() {
                    return Err(DeviceTreeImportError::Invalid(format!(
                        "property {name} is missing semicolon"
                    )));
                }
                let value_tokens = self.tokens[value_start..self.index].to_vec();
                self.index += 1;
                let property = property_from_tokens(&name, &value_tokens);
                let node = &mut self.nodes[node_index];
                if node.properties.len() >= MAX_PROPERTIES_PER_NODE {
                    return Err(DeviceTreeImportError::Invalid(format!(
                        "property count exceeds {MAX_PROPERTIES_PER_NODE} at {}",
                        node.path
                    )));
                }
                if name == "status" {
                    node.status = property.strings.first().cloned();
                }
                if name == "compatible" {
                    node.compatible = property.strings.clone();
                }
                node.references.extend(property.references.clone());
                node.properties.push(property);
                Ok(())
            }
            Token::Symbol(';') => {
                self.index = cursor + 1;
                let node = &mut self.nodes[node_index];
                node.properties.push(DeviceTreeProperty {
                    name,
                    ..Default::default()
                });
                Ok(())
            }
            _ => unreachable!(),
        }
    }

    fn expect_symbol(&mut self, symbol: char) -> Result<(), DeviceTreeImportError> {
        if self.peek_symbol(symbol) {
            self.index += 1;
            Ok(())
        } else {
            Err(DeviceTreeImportError::Invalid(format!(
                "expected {symbol:?}"
            )))
        }
    }

    fn peek_symbol(&self, symbol: char) -> bool {
        self.peek_symbol_at(0, symbol)
    }

    fn peek_symbol_at(&self, offset: usize, symbol: char) -> bool {
        matches!(self.tokens.get(self.index + offset), Some(Token::Symbol(value)) if *value == symbol)
    }

    fn skip_statement(&mut self) {
        while self.index < self.tokens.len() {
            let token = &self.tokens[self.index];
            self.index += 1;
            if matches!(token, Token::Symbol(';')) {
                break;
            }
        }
    }
}

fn finalize_document(document: &mut DeviceTreeDocument) {
    let labels: BTreeMap<String, String> = document
        .nodes
        .iter()
        .filter_map(|node| {
            node.label
                .as_ref()
                .map(|label| (label.clone(), node.path.clone()))
        })
        .collect();
    let mut inherited: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    let mut effective: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    for node in &document.nodes {
        let parent_cells = node
            .parent_path
            .as_ref()
            .and_then(|path| effective.get(path).copied())
            .unwrap_or((2, 1));
        inherited.insert(node.path.clone(), parent_cells);
        effective.insert(
            node.path.clone(),
            (
                property_number(node, "#address-cells").unwrap_or(parent_cells.0),
                property_number(node, "#size-cells").unwrap_or(parent_cells.1),
            ),
        );
    }

    for node in &mut document.nodes {
        let (address_cells, size_cells) = inherited.get(&node.path).copied().unwrap_or((2, 1));
        node.parent_address_cells = Some(address_cells);
        node.parent_size_cells = Some(size_cells);
        if let Some(property) = node
            .properties
            .iter()
            .find(|property| property.name == "reg")
        {
            node.reg = parse_reg(&property.cells, address_cells, size_cells);
        }
        for reference in &mut node.references {
            reference.resolved_path = labels.get(&reference.target).cloned().or_else(|| {
                if reference.target.starts_with("{") {
                    Some(reference.target.trim_matches(['{', '}']).into())
                } else {
                    None
                }
            });
        }
        for property in &node.properties {
            if is_gpio_property(&property.name) {
                for reference in &property.references {
                    node.gpios.push(DeviceTreeSpecifier {
                        property: property.name.clone(),
                        controller: reference.target.clone(),
                        resolved_controller_path: reference
                            .resolved_path
                            .clone()
                            .or_else(|| labels.get(&reference.target).cloned()),
                        args: reference.args.clone(),
                    });
                }
            }
            if is_interrupt_property(&property.name) {
                for reference in &property.references {
                    node.interrupts.push(DeviceTreeSpecifier {
                        property: property.name.clone(),
                        controller: reference.target.clone(),
                        resolved_controller_path: reference.resolved_path.clone(),
                        args: reference.args.clone(),
                    });
                }
                if property.name == "interrupts" && property.references.is_empty() {
                    node.interrupts.push(DeviceTreeSpecifier {
                        property: property.name.clone(),
                        controller: "implicit interrupt-parent".into(),
                        args: property.cells.clone(),
                        ..Default::default()
                    });
                }
            }
            if is_supply_property(&property.name) {
                for reference in &property.references {
                    node.supplies.push(reference.clone());
                }
            }
        }
        // Ensure references generated before finalization get their path too.
        for reference in &mut node.supplies {
            reference.resolved_path = labels.get(&reference.target).cloned();
        }
    }
}

fn property_number(node: &DeviceTreeNode, name: &str) -> Option<u32> {
    node.properties
        .iter()
        .find(|property| property.name == name)
        .and_then(|property| property.cells.first())
        .and_then(|cell| parse_u64(cell))
        .and_then(|value| u32::try_from(value).ok())
}

fn parse_reg(cells: &[String], address_cells: u32, size_cells: u32) -> Vec<DeviceTreeReg> {
    let address_cells = address_cells as usize;
    let size_cells = size_cells as usize;
    if address_cells == 0 || address_cells > 4 || size_cells > 4 {
        return Vec::new();
    }
    let stride = address_cells + size_cells;
    if stride == 0 {
        return Vec::new();
    }
    cells
        .chunks(stride)
        .filter(|chunk| chunk.len() == stride)
        .map(|chunk| DeviceTreeReg {
            address: combine_cells(&chunk[..address_cells]),
            size: if size_cells == 0 {
                None
            } else {
                combine_cells(&chunk[address_cells..])
            },
            cells: chunk.to_vec(),
        })
        .collect()
}

fn combine_cells(cells: &[String]) -> Option<u64> {
    let mut result = 0u64;
    for cell in cells {
        result = result.checked_shl(32)?;
        result = result.checked_add(parse_u64(cell)?)?;
    }
    Some(result)
}

fn is_gpio_property(name: &str) -> bool {
    name.ends_with("-gpios") || name.ends_with("-gpio") || name == "gpios" || name == "gpio"
}

fn is_interrupt_property(name: &str) -> bool {
    name == "interrupts"
        || name == "interrupts-extended"
        || name == "interrupt-parent"
        || name.starts_with("interrupt-")
}

fn is_supply_property(name: &str) -> bool {
    name.ends_with("-supply") || name.ends_with("-supplies") || name == "supplies"
}

fn property_from_tokens(name: &str, tokens: &[Token]) -> DeviceTreeProperty {
    let strings = tokens
        .iter()
        .filter_map(|token| match token {
            Token::String(value) => Some(value.clone()),
            _ => None,
        })
        .collect();
    let cells = angle_cells(tokens);
    let references = references_from_tokens(name, tokens);
    DeviceTreeProperty {
        name: name.into(),
        value: Some(token_text(tokens)),
        strings,
        cells,
        references,
    }
}

fn angle_cells(tokens: &[Token]) -> Vec<String> {
    let mut result = Vec::new();
    let mut depth = 0usize;
    for token in tokens {
        match token {
            Token::Symbol('<') => depth += 1,
            Token::Symbol('>') => depth = depth.saturating_sub(1),
            Token::Word(value) if depth > 0 => result.push(value.clone()),
            Token::String(value) if depth > 0 => result.push(value.clone()),
            _ => {}
        }
    }
    result
}

fn references_from_tokens(property: &str, tokens: &[Token]) -> Vec<DeviceTreeReference> {
    let mut result = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        if !matches!(tokens.get(index), Some(Token::Symbol('&'))) {
            index += 1;
            continue;
        }
        index += 1;
        let target = if matches!(tokens.get(index), Some(Token::Symbol('{'))) {
            let mut value = String::from("{");
            index += 1;
            while index < tokens.len() && !matches!(tokens[index], Token::Symbol('}')) {
                value.push_str(&token_text(std::slice::from_ref(&tokens[index])));
                index += 1;
            }
            if index < tokens.len() {
                value.push('}');
                index += 1;
            }
            value
        } else {
            let value = tokens
                .get(index)
                .map(|token| token_text(std::slice::from_ref(token)))
                .unwrap_or_default();
            index += 1;
            value
        };
        let mut args = Vec::new();
        // The opening `<` belongs to the specifier, before `&controller`.
        // Keep collecting cells until its matching `>`.
        let mut angle_depth = tokens[..index]
            .iter()
            .fold(0usize, |depth, token| match token {
                Token::Symbol('<') => depth + 1,
                Token::Symbol('>') => depth.saturating_sub(1),
                _ => depth,
            });
        while index < tokens.len() {
            match &tokens[index] {
                Token::Symbol('<') => angle_depth += 1,
                Token::Symbol('>') => {
                    if angle_depth == 0 {
                        break;
                    }
                    angle_depth -= 1;
                }
                Token::Symbol('&') if angle_depth == 0 => break,
                Token::Symbol(',') | Token::Symbol(';') if angle_depth == 0 => break,
                Token::Symbol('{') | Token::Symbol('}') if angle_depth == 0 => break,
                Token::Word(value) | Token::String(value) if angle_depth > 0 => {
                    args.push(value.clone())
                }
                _ => {}
            }
            index += 1;
        }
        result.push(DeviceTreeReference {
            property: property.into(),
            target,
            resolved_path: None,
            args,
        });
    }
    result
}

fn token_text(tokens: &[Token]) -> String {
    let mut result = String::new();
    for token in tokens {
        let text = match token {
            Token::Word(value) => value.as_str(),
            Token::String(value) => value.as_str(),
            Token::Symbol(value) => {
                result.push(*value);
                continue;
            }
        };
        if !result.is_empty()
            && !result.ends_with(['<', '[', '&', '{', ',', ':', '/'])
            && !matches!(
                token,
                Token::Symbol('>') | Token::Symbol(']') | Token::Symbol('}')
            )
        {
            result.push(' ');
        }
        result.push_str(text);
    }
    result
}

fn parse_u64(value: &str) -> Option<u64> {
    let value = value.trim();
    if let Some(value) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        u64::from_str_radix(value, 16).ok()
    } else if let Some(value) = value
        .strip_prefix("0b")
        .or_else(|| value.strip_prefix("0B"))
    {
        u64::from_str_radix(value, 2).ok()
    } else {
        value.parse().ok()
    }
}

fn lex(input: &str) -> Result<Vec<Token>, DeviceTreeImportError> {
    let mut result = Vec::new();
    let bytes = input.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'/') {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index += 2;
            let start = index;
            while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/') {
                index += 1;
            }
            if index + 1 >= bytes.len() {
                return Err(DeviceTreeImportError::Invalid(
                    "unterminated block comment".into(),
                ));
            }
            let _ = start;
            index += 2;
            continue;
        }
        if byte == b'"' {
            index += 1;
            let mut value = String::new();
            let mut closed = false;
            while index < bytes.len() {
                match bytes[index] {
                    b'"' => {
                        index += 1;
                        closed = true;
                        break;
                    }
                    b'\\' if index + 1 < bytes.len() => {
                        let escaped = bytes[index + 1];
                        value.push(match escaped {
                            b'n' => '\n',
                            b'r' => '\r',
                            b't' => '\t',
                            other => other as char,
                        });
                        index += 2;
                    }
                    byte => {
                        value.push(byte as char);
                        index += 1;
                    }
                }
            }
            if !closed {
                return Err(DeviceTreeImportError::Invalid(
                    "unterminated string literal".into(),
                ));
            }
            result.push(Token::String(value));
            continue;
        }
        if matches!(
            byte,
            b'{' | b'}' | b';' | b'=' | b'<' | b'>' | b'[' | b']' | b':' | b'&' | b','
        ) {
            result.push(Token::Symbol(byte as char));
            index += 1;
            continue;
        }
        // Keep slash as a symbol for root paths and /include/ directives.
        if byte == b'/' {
            result.push(Token::Symbol('/'));
            index += 1;
            continue;
        }
        let start = index;
        while index < bytes.len()
            && !bytes[index].is_ascii_whitespace()
            && !matches!(
                bytes[index],
                b'{' | b'}'
                    | b';'
                    | b'='
                    | b'<'
                    | b'>'
                    | b'['
                    | b']'
                    | b':'
                    | b'&'
                    | b','
                    | b'/'
                    | b'"'
            )
        {
            index += 1;
        }
        if start == index {
            return Err(DeviceTreeImportError::Invalid(format!(
                "unexpected byte 0x{:02x}",
                bytes[index]
            )));
        }
        let value = std::str::from_utf8(&bytes[start..index])
            .map_err(|_| DeviceTreeImportError::Invalid("input is not UTF-8".into()))?;
        result.push(Token::Word(value.into()));
    }
    Ok(result)
}
