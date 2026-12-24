//! Rust-owned constrained recognizer and generator for the reviewed
//! `truncateStart` graph.
//!
//! Python is only a tree-sitter input and I/O adapter: it serializes the raw
//! syntax trees, file metadata and parser versions into [`Input`].  Every
//! graph, fingerprint, eligibility, constant-extraction and generation
//! decision is made here and validated fail-closed against pinned reviewed
//! AST fingerprints.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const INPUT_SCHEMA: &str = "claude-bench-kernel.ts-input.v1";
const OUTPUT_SCHEMA: &str = "claude-bench-kernel.generated.v1";

const ENTRY: &str = "truncate-start/truncate-start.ts";
const ROOTS: &[&str] = &[ENTRY, "truncate-start/index.ts"];

const EXPECTED_FILES: &[&str] = &[
    "cell-width/cell-width.ts",
    "cell-width/first-wide-point/first-wide-point.ts",
    "cell-width/first-wide-point/index.ts",
    "cell-width/index.ts",
    "cell-width/wide-ranges/index.ts",
    "cell-width/wide-ranges/wide-ranges.ts",
    "cell-width/zero-width-ranges/index.ts",
    "cell-width/zero-width-ranges/zero-width-ranges.ts",
    "charged-width/charged-width.ts",
    "charged-width/index.ts",
    "truncate-start/index.ts",
    "truncate-start/truncate-start.ts",
];

const EXPECTED_TARGETS: &[(&str, &str, &str)] = &[
    (
        "truncate-start/truncate-start.ts",
        "chargedWidth",
        "charged-width/charged-width.ts",
    ),
    (
        "charged-width/charged-width.ts",
        "cellWidth",
        "cell-width/cell-width.ts",
    ),
    (
        "cell-width/cell-width.ts",
        "FIRST_WIDE_POINT",
        "cell-width/first-wide-point/first-wide-point.ts",
    ),
    (
        "cell-width/cell-width.ts",
        "WIDE_RANGES",
        "cell-width/wide-ranges/wide-ranges.ts",
    ),
    (
        "cell-width/cell-width.ts",
        "ZERO_WIDTH_RANGES",
        "cell-width/zero-width-ranges/zero-width-ranges.ts",
    ),
];

const EXPECTED_IMPORTS: &[(&str, &[(&str, &str)])] = &[
    (
        "truncate-start/truncate-start.ts",
        &[("chargedWidth", "../charged-width")],
    ),
    (
        "charged-width/charged-width.ts",
        &[("cellWidth", "../cell-width")],
    ),
    (
        "cell-width/cell-width.ts",
        &[
            ("FIRST_WIDE_POINT", "./first-wide-point"),
            ("WIDE_RANGES", "./wide-ranges"),
            ("ZERO_WIDTH_RANGES", "./zero-width-ranges"),
        ],
    ),
];

type Param = (&'static str, &'static str);
type ExpectedFunction = (&'static str, &'static str, &'static [Param]);

const TRUNCATE_PARAMS: &[Param] = &[("text", "string"), ("cells", "number")];
const TEXT_PARAMS: &[Param] = &[("text", "string")];

const EXPECTED_FUNCTIONS: &[ExpectedFunction] = &[
    (
        "truncate-start/truncate-start.ts",
        "truncateStart",
        TRUNCATE_PARAMS,
    ),
    (
        "charged-width/charged-width.ts",
        "chargedWidth",
        TEXT_PARAMS,
    ),
    ("cell-width/cell-width.ts", "cellWidth", TEXT_PARAMS),
];

const EXPECTED_CONSTANTS: &[(&str, &str, &str)] = &[
    (
        "cell-width/first-wide-point/first-wide-point.ts",
        "FIRST_WIDE_POINT",
        "scalar",
    ),
    (
        "cell-width/wide-ranges/wide-ranges.ts",
        "WIDE_RANGES",
        "pairs",
    ),
    (
        "cell-width/zero-width-ranges/zero-width-ranges.ts",
        "ZERO_WIDTH_RANGES",
        "pairs",
    ),
];

const EXPECTED_REEXPORTS: &[(&str, &[&str])] = &[
    (
        "truncate-start/index.ts",
        &["truncate-start/truncate-start.ts"],
    ),
    (
        "charged-width/index.ts",
        &["charged-width/charged-width.ts"],
    ),
    (
        "cell-width/index.ts",
        &[
            "cell-width/cell-width.ts",
            "cell-width/first-wide-point/index.ts",
            "cell-width/wide-ranges/index.ts",
            "cell-width/zero-width-ranges/index.ts",
        ],
    ),
    (
        "cell-width/first-wide-point/index.ts",
        &["cell-width/first-wide-point/first-wide-point.ts"],
    ),
    (
        "cell-width/wide-ranges/index.ts",
        &["cell-width/wide-ranges/wide-ranges.ts"],
    ),
    (
        "cell-width/zero-width-ranges/index.ts",
        &["cell-width/zero-width-ranges/zero-width-ranges.ts"],
    ),
];

// Canonical syntax-tree shape hashes (comments ignored).  Algorithm files pin
// every literal and operator; constant files pin structure with numeric values
// replaced by a placeholder so reviewed data-table updates can be regenerated.
const EXPECTED_ALGORITHM_SHAPES: &[(&str, &str)] = &[
    (
        "truncate-start/truncate-start.ts",
        "f59d019c78b17dc83d8f78b593c9a5ffb06052b6422846e34562caa15d336331",
    ),
    (
        "charged-width/charged-width.ts",
        "aac906ef6d5c219d3ea47ad66dfdd1778d4603bc35d414b486310bf79cf4b35b",
    ),
    (
        "cell-width/cell-width.ts",
        "683ed31f8c18d04e0ab24f3a0ab91b3a92cc1fd491af07ed415221c0b8c4df93",
    ),
];

const EXPECTED_CONSTANT_SHAPES: &[(&str, &str)] = &[
    (
        "cell-width/first-wide-point/first-wide-point.ts",
        "cde412377d59a68f8f3316bc1850611ca9a5bf7d6a5bbba31103c8dc180a9807",
    ),
    (
        "cell-width/wide-ranges/wide-ranges.ts",
        "be7e71ca2a9105618e7adc43d69656b51cc614111bed1a378f016114ae44989d",
    ),
    (
        "cell-width/zero-width-ranges/zero-width-ranges.ts",
        "ccbabc89fb99de7783454391646197d504824dd6ef2581fbd11db19bc193861e",
    ),
];

/// A fail-closed refusal with the same diagnostic text as the reviewed
/// generator contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal(pub String);

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refusal {}

#[derive(Debug, Clone, Deserialize)]
pub struct Input {
    pub schema: String,
    #[serde(default)]
    pub source_root: String,
    #[serde(default)]
    pub parser: Map<String, Value>,
    pub files: Vec<InputFile>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InputFile {
    pub path: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub bytes: usize,
    #[serde(default)]
    pub utf8_error: Option<String>,
    #[serde(default)]
    pub path_error: Option<String>,
    #[serde(default)]
    pub root: Option<AstNode>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AstNode {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub named: bool,
    #[serde(default)]
    pub field: Option<String>,
    #[serde(default)]
    pub start_line: u32,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub children: Vec<AstNode>,
    #[serde(default)]
    pub has_error: bool,
}

#[derive(Debug, Serialize)]
pub struct Generated {
    pub schema: &'static str,
    pub rust_text: String,
    pub graph_text: String,
    pub rust_sha256: String,
    pub graph_digest_sha256: String,
    pub entry_sha256: String,
}

#[derive(Debug, Clone)]
struct ImportInfo {
    bindings: Vec<String>,
    source: String,
    resolved: Option<String>,
    line: u32,
}

#[derive(Debug, Clone)]
struct ReexportInfo {
    source: String,
    resolved: Option<String>,
    line: u32,
}

#[derive(Debug, Clone)]
enum ExportKind {
    Function { params: Vec<(String, String)> },
    Constant { value_node: AstNode },
}

#[derive(Debug, Clone)]
struct Export {
    name: String,
    kind: ExportKind,
    line: u32,
}

#[derive(Debug, Clone)]
struct FileInfo {
    sha256: String,
    bytes: usize,
    root: AstNode,
    imports: Vec<ImportInfo>,
    reexports: Vec<ReexportInfo>,
    exports: Vec<Export>,
    barrel_default_self: bool,
}

impl FileInfo {
    fn export(&self, name: &str) -> Option<&Export> {
        self.exports.iter().find(|export| export.name == name)
    }

    fn export_names(&self) -> Vec<&str> {
        self.exports
            .iter()
            .map(|export| export.name.as_str())
            .collect()
    }
}

#[derive(Debug, Clone)]
struct PairConstant {
    low: u32,
    high: u32,
    low_raw: String,
    high_raw: String,
}

#[derive(Debug, Clone)]
enum Constant {
    Scalar { value: u32, raw: String },
    Pairs { pairs: Vec<PairConstant> },
}

impl Constant {
    fn graph_value(&self) -> Value {
        match self {
            Constant::Scalar { value, .. } => json!(value),
            Constant::Pairs { pairs } => Value::Array(
                pairs
                    .iter()
                    .map(|pair| json!([pair.low, pair.high]))
                    .collect(),
            ),
        }
    }
}

struct Graph {
    source_root: String,
    parser: Map<String, Value>,
    input_files: BTreeMap<String, InputFile>,
    files: BTreeMap<String, FileInfo>,
    reexport_targets: BTreeMap<String, Vec<String>>,
    constants: BTreeMap<String, Constant>,
    imports_by_file: BTreeMap<String, BTreeMap<String, String>>,
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn py_quote(text: &str) -> String {
    format!("'{text}'")
}

fn py_str_list(items: &[String]) -> String {
    let body = items
        .iter()
        .map(|item| py_quote(item))
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{body}]")
}

fn expected_target(rel: &str, binding: &str) -> Option<&'static str> {
    EXPECTED_TARGETS
        .iter()
        .find(|(file, name, _)| *file == rel && *name == binding)
        .map(|(_, _, target)| *target)
}

fn expected_imports(rel: &str) -> &'static [(&'static str, &'static str)] {
    EXPECTED_IMPORTS
        .iter()
        .find(|(file, _)| *file == rel)
        .map(|(_, pairs)| *pairs)
        .unwrap_or(&[])
}

fn expected_functions(rel: &str) -> Option<(&'static str, &'static [Param])> {
    EXPECTED_FUNCTIONS
        .iter()
        .find(|(file, _, _)| *file == rel)
        .map(|(_, name, params)| (*name, *params))
}

fn expected_reexports(rel: &str) -> Option<&'static [&'static str]> {
    EXPECTED_REEXPORTS
        .iter()
        .find(|(file, _)| *file == rel)
        .map(|(_, targets)| *targets)
}

fn algorithm_shape(rel: &str) -> Option<&'static str> {
    EXPECTED_ALGORITHM_SHAPES
        .iter()
        .find(|(file, _)| *file == rel)
        .map(|(_, shape)| *shape)
}

fn constant_shape(rel: &str) -> Option<&'static str> {
    EXPECTED_CONSTANT_SHAPES
        .iter()
        .find(|(file, _)| *file == rel)
        .map(|(_, shape)| *shape)
}

fn text_of(node: &AstNode) -> &str {
    node.text.as_deref().unwrap_or("")
}

fn child_by_field<'a>(node: &'a AstNode, field: &str) -> Option<&'a AstNode> {
    node.children
        .iter()
        .find(|child| child.field.as_deref() == Some(field))
}

fn named_children(node: &AstNode) -> impl Iterator<Item = &AstNode> {
    node.children.iter().filter(|child| child.named)
}

fn walk<'a>(node: &'a AstNode, out: &mut Vec<&'a AstNode>) {
    out.push(node);
    for child in &node.children {
        walk(child, out);
    }
}

#[derive(Clone, Copy)]
enum Numbers {
    Exact,
    Placeholder,
}

fn canonical(node: &AstNode, numbers: Numbers) -> Option<String> {
    if node.kind == "comment" {
        return None;
    }
    if node.kind == "number" {
        return Some(match numbers {
            Numbers::Placeholder => "number:<n>".to_string(),
            Numbers::Exact => format!("number:{}", text_of(node)),
        });
    }
    if node.children.is_empty() {
        return Some(format!("{}:{}", node.kind, text_of(node)));
    }
    let mut parts = Vec::new();
    for child in &node.children {
        if let Some(part) = canonical(child, numbers) {
            match child.field.as_deref() {
                Some(field) => parts.push(format!("{field}={part}")),
                None => parts.push(part),
            }
        }
    }
    Some(format!("{}({})", node.kind, parts.join(",")))
}

fn shape_hash(node: &AstNode, numbers: Numbers) -> Result<String, Refusal> {
    let signature =
        canonical(node, numbers).ok_or_else(|| Refusal("empty syntax tree".to_string()))?;
    Ok(sha256_hex(signature.as_bytes()))
}

fn valid_source_specifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|ch| matches!(ch, '.' | '/' | '_' | '-') || ch.is_ascii_alphanumeric())
}

fn parse_source_string(node: Option<&AstNode>) -> Result<String, Refusal> {
    let node =
        node.ok_or_else(|| Refusal("module specifier is not a plain string literal".to_string()))?;
    if node.kind != "string" {
        return Err(Refusal(
            "module specifier is not a plain string literal".to_string(),
        ));
    }
    let fragments = node
        .children
        .iter()
        .filter(|child| child.kind == "string_fragment")
        .collect::<Vec<_>>();
    if fragments.len() != 1 {
        return Err(Refusal(
            "module specifier must be one plain string fragment (no escapes)".to_string(),
        ));
    }
    let value = text_of(fragments[0]);
    if !valid_source_specifier(value) {
        return Err(Refusal(format!(
            "unsupported module specifier: {}",
            py_quote(value)
        )));
    }
    Ok(value.to_string())
}

fn parse_number(raw: &str) -> Result<u32, Refusal> {
    let valid = if let Some(rest) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_hexdigit() || ch == '_')
    } else {
        let mut chars = raw.chars();
        match chars.next() {
            Some(first) if first.is_ascii_digit() => {
                chars.all(|ch| ch.is_ascii_digit() || ch == '_')
            }
            _ => false,
        }
    };
    if !valid {
        return Err(Refusal(format!(
            "unsupported numeric literal: {}",
            py_quote(raw)
        )));
    }
    let clean = raw.replace('_', "");
    let parsed = if let Some(rest) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        u64::from_str_radix(rest, 16)
    } else {
        clean.parse::<u64>()
    };
    let value = match parsed {
        Ok(value) => value,
        Err(_) => {
            return Err(Refusal(format!(
                "numeric literal outside Unicode range: {}",
                py_quote(raw)
            )))
        }
    };
    if value > 0x10_FFFF {
        return Err(Refusal(format!(
            "numeric literal outside Unicode range: {}",
            py_quote(raw)
        )));
    }
    Ok(value as u32)
}

fn render_number(value: u32, original: &str) -> String {
    if original.starts_with("0x") || original.starts_with("0X") {
        let width = std::cmp::max(4, original.len().saturating_sub(2));
        format!("0x{value:0width$x}")
    } else {
        value.to_string()
    }
}

fn function_params(fn_node: &AstNode, rel: &str) -> Result<Vec<(String, String)>, Refusal> {
    let params_node = child_by_field(fn_node, "parameters")
        .ok_or_else(|| Refusal(format!("unsupported parameters in {rel}")))?;
    if params_node.kind != "formal_parameters" {
        return Err(Refusal(format!("unsupported parameters in {rel}")));
    }
    let mut params = Vec::new();
    for param in named_children(params_node) {
        if param.kind != "required_parameter" {
            return Err(Refusal(format!(
                "unsupported parameter node {} in {rel}",
                py_quote(&param.kind)
            )));
        }
        let pattern = child_by_field(param, "pattern");
        let type_annotation = child_by_field(param, "type");
        let pattern = match pattern {
            Some(node) if node.kind == "identifier" => node,
            _ => return Err(Refusal(format!("unsupported parameter in {rel}"))),
        };
        let type_annotation =
            type_annotation.ok_or_else(|| Refusal(format!("unsupported parameter in {rel}")))?;
        if type_annotation.kind != "type_annotation" {
            return Err(Refusal(format!("unsupported parameter in {rel}")));
        }
        let type_node = named_children(type_annotation)
            .next()
            .ok_or_else(|| Refusal(format!("missing parameter type in {rel}")))?;
        if type_node.kind != "predefined_type" {
            return Err(Refusal(format!(
                "unsupported parameter type {} in {rel}",
                py_quote(&type_node.kind)
            )));
        }
        params.push((text_of(pattern).to_string(), text_of(type_node).to_string()));
    }
    Ok(params)
}

fn read_import(rel: &str, node: &AstNode) -> Result<ImportInfo, Refusal> {
    let clause = node
        .children
        .iter()
        .find(|child| child.kind == "import_clause");
    let source = child_by_field(node, "source");
    let clause =
        clause.ok_or_else(|| Refusal(format!("side-effect import unsupported in {rel}")))?;
    let clause_named = named_children(clause).collect::<Vec<_>>();
    if clause.kind != "import_clause" || clause_named.len() != 1 {
        return Err(Refusal(format!(
            "only named imports are supported in {rel}"
        )));
    }
    let named = clause_named[0];
    if named.kind != "named_imports" {
        return Err(Refusal(format!(
            "unsupported import clause {} in {rel}",
            py_quote(&named.kind)
        )));
    }
    let spec = parse_source_string(source)?;
    let mut bindings = Vec::new();
    for specifier in named_children(named) {
        if specifier.kind != "import_specifier" {
            return Err(Refusal(format!(
                "unexpected import child {} in {rel}",
                py_quote(&specifier.kind)
            )));
        }
        let name = child_by_field(specifier, "name");
        let alias = child_by_field(specifier, "alias");
        let name = match name {
            Some(node) if node.kind == "identifier" => node,
            _ => return Err(Refusal(format!("bad import binding in {rel}"))),
        };
        if alias.is_some() {
            return Err(Refusal(format!("aliased imports unsupported in {rel}")));
        }
        bindings.push(text_of(name).to_string());
    }
    if bindings.is_empty() {
        return Err(Refusal(format!("empty import in {rel}")));
    }
    Ok(ImportInfo {
        bindings,
        source: spec,
        resolved: None,
        line: node.start_line,
    })
}

fn read_export(rel: &str, node: &AstNode, info: &mut FileInfo) -> Result<(), Refusal> {
    let declaration = child_by_field(node, "declaration");
    let source = child_by_field(node, "source");
    let has_namespace = node
        .children
        .iter()
        .any(|child| child.kind == "namespace_export");
    if let Some(declaration) = declaration {
        if source.is_some() || has_namespace {
            return Err(Refusal(format!("unsupported combined export in {rel}")));
        }
        if declaration.kind == "function_declaration" {
            let name_node = child_by_field(declaration, "name")
                .filter(|candidate| candidate.kind == "identifier")
                .ok_or_else(|| Refusal(format!("bad function name in {rel}")))?;
            let name = text_of(name_node).to_string();
            let params = function_params(declaration, rel)?;
            info.exports.push(Export {
                name,
                kind: ExportKind::Function { params },
                line: declaration.start_line,
            });
        } else if declaration.kind == "lexical_declaration" {
            let specifiers = named_children(declaration).collect::<Vec<_>>();
            if specifiers.len() != 1 || specifiers[0].kind != "variable_declarator" {
                return Err(Refusal(format!(
                    "constant export must be one declarator in {rel}"
                )));
            }
            let declarator = specifiers[0];
            let name_node = child_by_field(declarator, "name");
            let value_node = child_by_field(declarator, "value");
            let name_node = match name_node {
                Some(node) if node.kind == "identifier" && value_node.is_some() => node,
                _ => return Err(Refusal(format!("bad constant export in {rel}"))),
            };
            let value_node = value_node.expect("checked above").clone();
            info.exports.push(Export {
                name: text_of(name_node).to_string(),
                kind: ExportKind::Constant { value_node },
                line: declarator.start_line,
            });
        } else {
            return Err(Refusal(format!(
                "unsupported exported declaration {} in {rel}",
                py_quote(&declaration.kind)
            )));
        }
        return Ok(());
    }
    let source = source.ok_or_else(|| Refusal(format!("unsupported export form in {rel}")))?;
    let spec = parse_source_string(Some(source))?;
    if has_namespace {
        let namespace = node
            .children
            .iter()
            .find(|child| child.kind == "namespace_export")
            .expect("namespace checked above");
        let name_node = named_children(namespace).next();
        let name_matches = name_node
            .map(|candidate| text_of(candidate) == "default")
            .unwrap_or(false);
        if !name_matches || spec != "." {
            return Err(Refusal(format!(
                "only 'export * as default from .' is supported in barrel {rel}"
            )));
        }
        info.barrel_default_self = true;
        return Ok(());
    }
    if node
        .children
        .iter()
        .any(|child| child.kind == "export_clause")
    {
        return Err(Refusal(format!(
            "named re-export clause unsupported in {rel}"
        )));
    }
    info.reexports.push(ReexportInfo {
        source: spec,
        resolved: None,
        line: node.start_line,
    });
    Ok(())
}

fn with_ts_suffix(path: &str) -> String {
    let mut out = String::new();
    let name = match path.rfind('/') {
        Some(slash) => {
            out.push_str(&path[..=slash]);
            &path[slash + 1..]
        }
        None => path,
    };
    if let Some(dot) = name.rfind('.') {
        if dot > 0 {
            out.push_str(&name[..dot]);
            out.push_str(".ts");
            return out;
        }
    }
    out.push_str(name);
    out.push_str(".ts");
    out
}

fn normalize_base(from_rel: &str, spec: &str) -> Option<String> {
    let parent = match from_rel.rfind('/') {
        Some(slash) => &from_rel[..slash],
        None => "",
    };
    let mut parts = if parent.is_empty() {
        Vec::new()
    } else {
        parent.split('/').map(str::to_string).collect::<Vec<_>>()
    };
    for part in spec.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            component => parts.push(component.to_string()),
        }
    }
    Some(parts.join("/"))
}

impl Graph {
    fn from_input(input: &Input) -> Result<Self, Refusal> {
        if input.schema != INPUT_SCHEMA {
            return Err(Refusal(format!(
                "unsupported input schema: {}",
                py_quote(&input.schema)
            )));
        }
        let mut input_files = BTreeMap::new();
        for file in &input.files {
            if input_files
                .insert(file.path.clone(), file.clone())
                .is_some()
            {
                return Err(Refusal(format!("duplicate input file: {}", file.path)));
            }
        }
        Ok(Graph {
            source_root: input.source_root.clone(),
            parser: input.parser.clone(),
            input_files,
            files: BTreeMap::new(),
            reexport_targets: BTreeMap::new(),
            constants: BTreeMap::new(),
            imports_by_file: BTreeMap::new(),
        })
    }

    fn parse_file(&self, rel: &str) -> Result<FileInfo, Refusal> {
        let input = self
            .input_files
            .get(rel)
            .ok_or_else(|| Refusal(format!("missing source file: {rel}")))?;
        if let Some(error) = &input.path_error {
            return Err(Refusal(error.clone()));
        }
        if let Some(error) = &input.utf8_error {
            return Err(Refusal(format!("source is not UTF-8: {rel}: {error}")));
        }
        let root = input
            .root
            .clone()
            .ok_or_else(|| Refusal(format!("missing syntax tree: {rel}")))?;
        if root.has_error {
            return Err(Refusal(format!("syntax error in {rel}")));
        }
        let mut info = FileInfo {
            sha256: input.sha256.clone(),
            bytes: input.bytes,
            root: root.clone(),
            imports: Vec::new(),
            reexports: Vec::new(),
            exports: Vec::new(),
            barrel_default_self: false,
        };
        for node in &root.children {
            if node.kind == "comment" {
                continue;
            }
            if node.kind == "import_statement" {
                info.imports.push(read_import(rel, node)?);
            } else if node.kind == "export_statement" {
                read_export(rel, node, &mut info)?;
            } else {
                return Err(Refusal(format!(
                    "unsupported top-level statement {} in {rel}",
                    py_quote(&node.kind)
                )));
            }
        }
        Ok(info)
    }

    fn resolve_module(&self, from_rel: &str, specifier: &str) -> Result<String, Refusal> {
        if !specifier.starts_with('.') {
            return Err(Refusal(format!(
                "non-relative import {} in {from_rel}",
                py_quote(specifier)
            )));
        }
        let base = normalize_base(from_rel, specifier).ok_or_else(|| {
            Refusal(format!(
                "cannot resolve module {} from {from_rel}",
                py_quote(specifier)
            ))
        })?;
        let mut candidates = Vec::new();
        if specifier.ends_with(".js") {
            candidates.push(with_ts_suffix(&base));
        }
        candidates.push(base.clone());
        candidates.push(with_ts_suffix(&base));
        for candidate in candidates {
            if self.input_files.contains_key(&candidate) {
                return Ok(candidate);
            }
            let index = if candidate.is_empty() {
                "index.ts".to_string()
            } else {
                format!("{candidate}/index.ts")
            };
            if self.input_files.contains_key(&index) {
                return Ok(index);
            }
        }
        Err(Refusal(format!(
            "cannot resolve module {} from {from_rel}",
            py_quote(specifier)
        )))
    }

    fn discover(&mut self) -> Result<(), Refusal> {
        let mut queue = VecDeque::new();
        for root in ROOTS {
            queue.push_back((*root).to_string());
        }
        while let Some(rel) = queue.pop_front() {
            if !self.files.contains_key(&rel) {
                let info = self.parse_file(&rel)?;
                self.files.insert(rel.clone(), info);
            }
            let (import_count, reexport_count) = {
                let info = self.files.get(&rel).expect("just parsed");
                (info.imports.len(), info.reexports.len())
            };
            for index in 0..import_count {
                let source = self.files[&rel].imports[index].source.clone();
                let target = self.resolve_module(&rel, &source)?;
                self.files.get_mut(&rel).expect("present").imports[index].resolved =
                    Some(target.clone());
                if !self.files.contains_key(&target) {
                    queue.push_back(target);
                }
            }
            for index in 0..reexport_count {
                let source = self.files[&rel].reexports[index].source.clone();
                let target = self.resolve_module(&rel, &source)?;
                self.files.get_mut(&rel).expect("present").reexports[index].resolved =
                    Some(target.clone());
                if !self.files.contains_key(&target) {
                    queue.push_back(target);
                }
            }
        }
        let actual = self.files.keys().cloned().collect::<Vec<_>>();
        let expected = EXPECTED_FILES
            .iter()
            .map(|path| (*path).to_string())
            .collect::<Vec<_>>();
        if actual != expected {
            let extra = actual
                .iter()
                .filter(|path| !expected.contains(path))
                .cloned()
                .collect::<Vec<_>>();
            let missing = expected
                .iter()
                .filter(|path| !actual.contains(path))
                .cloned()
                .collect::<Vec<_>>();
            return Err(Refusal(format!(
                "source graph closure changed (extra={}, missing={})",
                py_str_list(&extra),
                py_str_list(&missing)
            )));
        }
        Ok(())
    }

    fn resolve_symbol(
        &self,
        module_rel: &str,
        symbol: &str,
        seen: &mut BTreeSet<(String, String)>,
    ) -> Result<(String, Export), Refusal> {
        let key = (module_rel.to_string(), symbol.to_string());
        if seen.contains(&key) {
            return Err(Refusal(format!(
                "cyclic export resolution for {module_rel}#{symbol}"
            )));
        }
        seen.insert(key);
        let info = self
            .files
            .get(module_rel)
            .ok_or_else(|| Refusal(format!("symbol {symbol} is not exported by {module_rel}")))?;
        if let Some(export) = info.export(symbol) {
            return Ok((module_rel.to_string(), export.clone()));
        }
        let mut matches = Vec::new();
        for reexport in &info.reexports {
            let resolved = reexport.resolved.as_deref().ok_or_else(|| {
                Refusal(format!("symbol {symbol} is not exported by {module_rel}"))
            })?;
            match self.resolve_symbol(resolved, symbol, seen) {
                Ok(found) => matches.push(found),
                Err(error) if error.0.contains("is not exported") => {}
                Err(error) => return Err(error),
            }
        }
        if matches.is_empty() {
            return Err(Refusal(format!(
                "symbol {symbol} is not exported by {module_rel}"
            )));
        }
        if matches.len() > 1 {
            return Err(Refusal(format!(
                "ambiguous re-export of {symbol} from {module_rel}"
            )));
        }
        Ok(matches.remove(0))
    }

    fn validate(&mut self) -> Result<(), Refusal> {
        self.discover()?;
        for rel in EXPECTED_FILES {
            let info = self.files.get(*rel).expect("closure checked");
            let mut pairs = Vec::new();
            for import in &info.imports {
                let resolved = import
                    .resolved
                    .as_deref()
                    .ok_or_else(|| Refusal(format!("imports changed in {rel}")))?;
                for binding in &import.bindings {
                    pairs.push((binding.clone(), import.source.clone()));
                    let mut seen = BTreeSet::new();
                    let (target_rel, _) = self.resolve_symbol(resolved, binding, &mut seen)?;
                    let expected = expected_target(rel, binding);
                    if expected.is_none() || expected != Some(target_rel.as_str()) {
                        return Err(Refusal(format!(
                            "unexpected import {binding} in {rel} resolves to {target_rel}"
                        )));
                    }
                }
            }
            let expected_pairs = expected_imports(rel);
            let pairs_match = pairs.len() == expected_pairs.len()
                && pairs.iter().zip(expected_pairs.iter()).all(
                    |((binding, source), (expected_binding, expected_source))| {
                        binding == expected_binding && source == expected_source
                    },
                );
            if !pairs_match {
                let expected_text = expected_pairs
                    .iter()
                    .map(|(binding, source)| {
                        format!("({}, {})", py_quote(binding), py_quote(source))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let found_text = pairs
                    .iter()
                    .map(|(binding, source)| {
                        format!("({}, {})", py_quote(binding), py_quote(source))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(Refusal(format!(
                    "imports changed in {rel}: expected [{expected_text}], found [{found_text}]"
                )));
            }
            for reexport in &info.reexports {
                let target = reexport
                    .resolved
                    .clone()
                    .ok_or_else(|| Refusal(format!("unexpected re-export in {rel}")))?;
                if expected_reexports(rel).is_none() {
                    return Err(Refusal(format!("unexpected re-export in {rel}")));
                }
                self.reexport_targets
                    .entry(rel.to_string())
                    .or_default()
                    .push(target);
            }
            if let Some(expected_targets) = expected_reexports(rel) {
                let targets = self.reexport_targets.get(*rel).cloned().unwrap_or_default();
                let matches = targets.len() == expected_targets.len()
                    && targets
                        .iter()
                        .zip(expected_targets.iter())
                        .all(|(target, expected)| target == expected);
                if !matches {
                    let expected_list = expected_targets
                        .iter()
                        .map(|target| (*target).to_string())
                        .collect::<Vec<_>>();
                    return Err(Refusal(format!(
                        "re-exports changed in {rel}: expected {}, found {}",
                        py_str_list(&expected_list),
                        py_str_list(&targets)
                    )));
                }
                if !info.barrel_default_self {
                    return Err(Refusal(format!(
                        "barrel {rel} lost its default self export"
                    )));
                }
            } else if !info.reexports.is_empty() || info.barrel_default_self {
                return Err(Refusal(format!("unexpected barrel export in {rel}")));
            }
        }
        for (rel, name, params) in EXPECTED_FUNCTIONS {
            let info = self.files.get(*rel).expect("closure checked");
            let names = info
                .export_names()
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>();
            if names != vec![(*name).to_string()] {
                return Err(Refusal(format!(
                    "exports changed in {rel}: expected [{}], found {}",
                    py_quote(name),
                    py_str_list(&names)
                )));
            }
            let export = info.export(name).expect("name checked");
            let found_params = match &export.kind {
                ExportKind::Function { params } => params,
                ExportKind::Constant { .. } => {
                    return Err(Refusal(format!(
                        "export {name} in {rel} is no longer a function"
                    )))
                }
            };
            let params_match = found_params.len() == params.len()
                && found_params.iter().zip(params.iter()).all(
                    |((found_name, found_type), (expected_name, expected_type))| {
                        found_name == expected_name && found_type == expected_type
                    },
                );
            if !params_match {
                let expected_text = params
                    .iter()
                    .map(|(param, kind)| format!("({}, {})", py_quote(param), py_quote(kind)))
                    .collect::<Vec<_>>()
                    .join(", ");
                let found_text = found_params
                    .iter()
                    .map(|(param, kind)| format!("({}, {})", py_quote(param), py_quote(kind)))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(Refusal(format!(
                    "signature changed for {name}: expected [{expected_text}], found [{found_text}]"
                )));
            }
            let actual_shape = shape_hash(&info.root, Numbers::Exact)?;
            let expected_shape = algorithm_shape(rel).expect("reviewed algorithm shape");
            if actual_shape != expected_shape {
                return Err(Refusal(format!(
                    "unsupported algorithm change in {rel}: syntax-tree shape sha256={actual_shape} != reviewed {expected_shape}"
                )));
            }
        }
        for (rel, name, kind) in EXPECTED_CONSTANTS {
            let info = self.files.get(*rel).expect("closure checked");
            let names = info
                .export_names()
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>();
            if names != vec![(*name).to_string()] {
                return Err(Refusal(format!(
                    "exports changed in {rel}: expected [{}], found {}",
                    py_quote(name),
                    py_str_list(&names)
                )));
            }
            let actual_shape = shape_hash(&info.root, Numbers::Placeholder)?;
            let expected_shape = constant_shape(rel).expect("reviewed constant shape");
            if actual_shape != expected_shape {
                return Err(Refusal(format!(
                    "unsupported constant shape in {rel}: syntax-tree shape sha256={actual_shape} != reviewed {expected_shape}"
                )));
            }
            let export = info.export(name).expect("name checked");
            if !matches!(export.kind, ExportKind::Constant { .. }) {
                return Err(Refusal(format!(
                    "export {name} in {rel} is no longer a constant"
                )));
            }
            let value_node = match &export.kind {
                ExportKind::Constant { value_node } => value_node,
                _ => unreachable!(),
            };
            let constant = extract_constant(name, kind, value_node)?;
            self.constants.insert((*name).to_string(), constant);
        }
        for (rel, info) in &self.files {
            let mut bindings = BTreeMap::new();
            for import in &info.imports {
                let resolved = import.resolved.as_deref().expect("discovered");
                for binding in &import.bindings {
                    let mut seen = BTreeSet::new();
                    let (target_rel, _) = self.resolve_symbol(resolved, binding, &mut seen)?;
                    bindings.insert(binding.clone(), target_rel);
                }
            }
            self.imports_by_file.insert(rel.clone(), bindings);
        }
        Ok(())
    }

    fn build_evidence(&self) -> Result<Value, Refusal> {
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        let mut function_nodes = BTreeMap::new();
        for rel in EXPECTED_FILES {
            let info = self.files.get(*rel).expect("validated");
            let role = if expected_reexports(rel).is_some() {
                "barrel"
            } else if expected_functions(rel).is_some() {
                "algorithm"
            } else {
                "constant"
            };
            nodes.push(json!({
                "id": format!("file:{rel}"),
                "kind": "file",
                "role": role,
                "path": rel,
                "sha256": info.sha256,
                "bytes": info.bytes,
                "ast_shape_sha256": shape_hash(
                    &info.root,
                    if role == "algorithm" { Numbers::Exact } else { Numbers::Placeholder }
                )?,
            }));
            let mut exports = info.exports.clone();
            exports.sort_by(|left, right| left.name.cmp(&right.name));
            for export in exports {
                let node_id = format!("symbol:{rel}#{}", export.name);
                let mut symbol = serde_json::Map::new();
                symbol.insert("id".to_string(), json!(node_id));
                match &export.kind {
                    ExportKind::Function { params } => {
                        symbol.insert("kind".to_string(), json!("function"));
                        symbol.insert("name".to_string(), json!(export.name));
                        symbol.insert("file".to_string(), json!(rel));
                        symbol.insert("line".to_string(), json!(export.line));
                        let params_json = params
                            .iter()
                            .map(|(name, kind)| json!([name, kind]))
                            .collect::<Vec<_>>();
                        symbol.insert("params".to_string(), Value::Array(params_json));
                        let declaration = find_function_declaration(&info.root, &export.name)
                            .ok_or_else(|| {
                                Refusal(format!(
                                    "missing function declaration {} in {rel}",
                                    export.name
                                ))
                            })?;
                        function_nodes.insert(
                            ((*rel).to_string(), export.name.clone()),
                            declaration.clone(),
                        );
                    }
                    ExportKind::Constant { .. } => {
                        symbol.insert("kind".to_string(), json!("constant"));
                        symbol.insert("name".to_string(), json!(export.name));
                        symbol.insert("file".to_string(), json!(rel));
                        symbol.insert("line".to_string(), json!(export.line));
                        let constant = self
                            .constants
                            .get(&export.name)
                            .expect("constant extracted");
                        symbol.insert("value".to_string(), constant.graph_value());
                    }
                }
                nodes.push(Value::Object(symbol));
            }
            for import in &info.imports {
                let resolved = import.resolved.as_deref().expect("discovered");
                for binding in &import.bindings {
                    let mut seen = BTreeSet::new();
                    let (target_rel, _) = self.resolve_symbol(resolved, binding, &mut seen)?;
                    edges.push(json!({
                        "from": format!("file:{rel}"),
                        "to": format!("file:{target_rel}"),
                        "kind": "import",
                        "binding": binding,
                        "specifier": import.source,
                        "line": import.line,
                    }));
                    edges.push(json!({
                        "from": format!("file:{rel}"),
                        "to": format!("symbol:{target_rel}#{binding}"),
                        "kind": "import-symbol",
                        "binding": binding,
                        "line": import.line,
                    }));
                }
            }
            for reexport in &info.reexports {
                edges.push(json!({
                    "from": format!("file:{rel}"),
                    "to": format!("file:{}", reexport.resolved.as_deref().expect("discovered")),
                    "kind": "reexport",
                    "specifier": reexport.source,
                    "line": reexport.line,
                }));
            }
        }
        for ((rel, name), fn_node) in &function_nodes {
            let imports = self.imports_by_file.get(rel).expect("imports recorded");
            let mut seen_edges: BTreeSet<(String, String, String, u32)> = BTreeSet::new();
            for node in walk_all(fn_node) {
                if node.kind == "call_expression" {
                    if let Some(callee) = child_by_field(node, "function") {
                        if callee.kind == "identifier" {
                            let callee_name = text_of(callee);
                            if let Some(target_rel) = imports.get(callee_name) {
                                let key = (
                                    "call".to_string(),
                                    target_rel.clone(),
                                    callee_name.to_string(),
                                    node.start_line,
                                );
                                if seen_edges.insert(key) {
                                    edges.push(json!({
                                        "from": format!("symbol:{rel}#{name}"),
                                        "to": format!("symbol:{target_rel}#{callee_name}"),
                                        "kind": "call",
                                        "via": callee_name,
                                        "line": node.start_line,
                                    }));
                                }
                            }
                        }
                    }
                }
                if node.kind == "identifier" {
                    let ident = text_of(node);
                    if let Some(target_rel) = imports.get(ident) {
                        let key = (
                            "reference".to_string(),
                            target_rel.clone(),
                            ident.to_string(),
                            node.start_line,
                        );
                        if seen_edges.insert(key) {
                            edges.push(json!({
                                "from": format!("symbol:{rel}#{name}"),
                                "to": format!("symbol:{target_rel}#{ident}"),
                                "kind": "reference",
                                "via": ident,
                                "line": node.start_line,
                            }));
                        }
                    }
                }
            }
        }
        let mut unique_edges = BTreeMap::new();
        for edge in edges {
            let key = serde_json::to_string(&edge)
                .map_err(|error| Refusal(format!("cannot serialize edge: {error}")))?;
            unique_edges.insert(key, edge);
        }
        let sorted_edges = unique_edges.into_values().collect::<Vec<_>>();
        nodes.sort_by(|left, right| {
            left.get("id")
                .and_then(Value::as_str)
                .cmp(&right.get("id").and_then(Value::as_str))
        });
        let files = EXPECTED_FILES
            .iter()
            .map(|rel| {
                let info = self.files.get(*rel).expect("validated");
                json!({
                    "path": rel,
                    "sha256": info.sha256,
                    "bytes": info.bytes,
                })
            })
            .collect::<Vec<_>>();
        Ok(json!({
            "schema": "claude-bench-kernel.ts-graph.v1",
            "entry": ENTRY,
            "source_root": self.source_root,
            "parser": Value::Object(self.parser.clone()),
            "files": files,
            "nodes": nodes,
            "edges": sorted_edges,
        }))
    }

    fn graph_value_parts(&self, graph: &Value) -> (String, Value) {
        let serialized = serde_json::to_string(graph).expect("graph serializes");
        let digest = sha256_hex(serialized.as_bytes());
        let mut full = graph.clone();
        full.as_object_mut()
            .expect("graph is an object")
            .insert("digest_sha256".to_string(), json!(digest));
        (digest, full)
    }
}

fn find_function_declaration<'a>(root: &'a AstNode, name: &str) -> Option<&'a AstNode> {
    for node in &root.children {
        if node.kind == "export_statement" {
            if let Some(declaration) = child_by_field(node, "declaration") {
                if declaration.kind == "function_declaration" {
                    if let Some(name_node) = child_by_field(declaration, "name") {
                        if text_of(name_node) == name {
                            return Some(declaration);
                        }
                    }
                }
            }
        }
    }
    None
}

fn walk_all(node: &AstNode) -> Vec<&AstNode> {
    let mut out = Vec::new();
    walk(node, &mut out);
    out
}

fn extract_constant(name: &str, kind: &str, value_node: &AstNode) -> Result<Constant, Refusal> {
    match kind {
        "scalar" => {
            let mut nodes = Vec::new();
            walk(value_node, &mut nodes);
            let numbers = nodes
                .into_iter()
                .filter(|node| node.kind == "number")
                .collect::<Vec<_>>();
            if numbers.len() != 1 {
                return Err(Refusal(format!("{name} must be one numeric literal")));
            }
            let raw = text_of(numbers[0]).to_string();
            let value = parse_number(&raw)?;
            Ok(Constant::Scalar { value, raw })
        }
        "pairs" => {
            if value_node.kind != "array" {
                return Err(Refusal(format!("{name} must be an array of pairs")));
            }
            let mut pairs = Vec::new();
            for child in named_children(value_node) {
                if child.kind != "array" {
                    return Err(Refusal(format!(
                        "{name} elements must be [low, high] pairs"
                    )));
                }
                let pair_nodes = named_children(child).collect::<Vec<_>>();
                if pair_nodes.len() != 2 || pair_nodes.iter().any(|node| node.kind != "number") {
                    return Err(Refusal(format!(
                        "{name} elements must be [low, high] pairs"
                    )));
                }
                let low_raw = text_of(pair_nodes[0]).to_string();
                let high_raw = text_of(pair_nodes[1]).to_string();
                let low = parse_number(&low_raw)?;
                let high = parse_number(&high_raw)?;
                if low > high {
                    return Err(Refusal(format!(
                        "{name} range has low > high: {low_raw}..{high_raw}"
                    )));
                }
                pairs.push(PairConstant {
                    low,
                    high,
                    low_raw,
                    high_raw,
                });
            }
            if pairs.is_empty() {
                return Err(Refusal(format!("{name} must not be empty")));
            }
            Ok(Constant::Pairs { pairs })
        }
        other => Err(Refusal(format!("unknown constant kind {other}"))),
    }
}

fn render_rust(
    graph: &Value,
    digest: &str,
    constants: &BTreeMap<String, Constant>,
) -> Result<String, Refusal> {
    let entry_hash = graph["files"]
        .as_array()
        .and_then(|files| {
            files.iter().find_map(|file| {
                if file["path"].as_str() == Some(ENTRY) {
                    file["sha256"].as_str().map(str::to_string)
                } else {
                    None
                }
            })
        })
        .ok_or_else(|| Refusal("missing entry file hash".to_string()))?;
    let parser = graph["parser"].as_object().cloned().unwrap_or_default();
    let ts_version = parser
        .get("tree-sitter")
        .and_then(Value::as_str)
        .unwrap_or("?");
    let tst_version = parser
        .get("tree-sitter-typescript")
        .and_then(Value::as_str)
        .unwrap_or("?");
    let first = match constants.get("FIRST_WIDE_POINT") {
        Some(Constant::Scalar { value, raw }) => (*value, raw.as_str()),
        _ => return Err(Refusal("missing scalar FIRST_WIDE_POINT".to_string())),
    };
    let wide = pair_lines(constants, "WIDE_RANGES")?;
    let zero = pair_lines(constants, "ZERO_WIDTH_RANGES")?;
    Ok(format!(
        r#"// @generated by claude_bench/kernel/generate.py; do not edit by hand.
// Source: mods/diff/hooks/views/layout/truncate-start/truncate-start.ts
// Source sha256: {entry_hash}
// TS graph digest sha256: {digest}
// Parser: tree-sitter {ts_version} / tree-sitter-typescript {tst_version}
//
// Borrowed/reduced-copy candidate for the reviewed truncateStart graph:
//   truncateStart -> chargedWidth -> cellWidth -> FIRST_WIDE_POINT/WIDE_RANGES/ZERO_WIDTH_RANGES
// Fitting inputs return Cow::Borrowed with no allocation.  Truncated inputs
// scan backwards over Unicode scalar values and allocate one exact output
// string instead of rebuilding candidates in a loop.

use std::borrow::Cow;

/// Lowest code point that needs a width table lookup.
pub const FIRST_WIDE_POINT: u32 = {first_value};

/// Code point ranges drawn two cells wide by the terminal width model.
pub const WIDE_RANGES: &[(u32, u32)] = &[
{wide}
];

/// Code point ranges drawn in zero cells (combining marks, zero-width
/// spaces/joiners and variation selectors).
pub const ZERO_WIDTH_RANGES: &[(u32, u32)] = &[
{zero}
];

#[inline]
fn cell_width_point(point: u32) -> usize {{
    if point < FIRST_WIDE_POINT {{
        return 1;
    }}
    if ZERO_WIDTH_RANGES
        .iter()
        .any(|&(low, high)| point >= low && point <= high)
    {{
        return 0;
    }}
    if WIDE_RANGES
        .iter()
        .any(|&(low, high)| point >= low && point <= high)
    {{
        return 2;
    }}
    1
}}

/// Terminal-cell width of a sanitized string: one per code point, two for a
/// wide one, none for a combining or zero-width one.
#[inline]
pub fn cell_width(text: &str) -> usize {{
    text.chars().map(|ch| cell_width_point(ch as u32)).sum()
}}

#[inline]
fn charged_width_point(point: u32) -> usize {{
    cell_width_point(point).max(1)
}}

/// `cellWidth`, but charging at least one cell per code point.
#[inline]
pub fn charged_width(text: &str) -> usize {{
    text.chars().map(|ch| charged_width_point(ch as u32)).sum()
}}

/// Cut a path from its start to fit a non-negative integer `cells` budget,
/// keeping its tail and prefixing `…`.  Returns the input borrowed when it
/// fits; otherwise allocates one output string for the ellipsis and tail.
#[must_use]
pub fn truncate_start<'a>(text: &'a str, cells: usize) -> Cow<'a, str> {{
    if charged_width(text) <= cells {{
        return Cow::Borrowed(text);
    }}
    let mut suffix_start = text.len();
    let mut kept_width = 0usize;
    for (index, ch) in text.char_indices().rev() {{
        let width = charged_width_point(ch as u32);
        if kept_width + width + 1 > cells {{
            break;
        }}
        kept_width += width;
        suffix_start = index;
    }}
    let tail = &text[suffix_start..];
    let mut output = String::with_capacity('…'.len_utf8() + tail.len());
    output.push('…');
    output.push_str(tail);
    Cow::Owned(output)
}}
"#,
        first_value = render_number(first.0, first.1),
    ))
}

fn pair_lines(constants: &BTreeMap<String, Constant>, name: &str) -> Result<String, Refusal> {
    let pairs = match constants.get(name) {
        Some(Constant::Pairs { pairs }) => pairs,
        _ => return Err(Refusal(format!("missing pair table {name}"))),
    };
    Ok(pairs
        .iter()
        .map(|pair| {
            format!(
                "    ({}, {}),",
                render_number(pair.low, &pair.low_raw),
                render_number(pair.high, &pair.high_raw)
            )
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

/// Run full recognition, fail-closed validation, constant extraction and
/// generation.  No output is returned unless every reviewed check passes.
pub fn generate(input: &Input) -> Result<Generated, Refusal> {
    let mut graph = Graph::from_input(input)?;
    graph.validate()?;
    let graph_without_digest = graph.build_evidence()?;
    let (digest, graph_with_digest) = graph.graph_value_parts(&graph_without_digest);
    let rust_text = render_rust(&graph_with_digest, &digest, &graph.constants)?;
    let rust_sha256 = sha256_hex(rust_text.as_bytes());
    let entry_sha256 = graph.files[ENTRY].sha256.clone();
    let graph_text = serde_json::to_string_pretty(&graph_with_digest)
        .map_err(|error| Refusal(format!("cannot serialize graph: {error}")))?
        + "\n";
    Ok(Generated {
        schema: OUTPUT_SCHEMA,
        rust_text,
        graph_text,
        rust_sha256,
        graph_digest_sha256: digest,
        entry_sha256,
    })
}

/// Report the reviewed shapes for diagnostic use (`--print-shapes`).
pub fn shapes(input: &Input) -> Result<String, Refusal> {
    let mut graph = Graph::from_input(input)?;
    graph.discover()?;
    let mut out = String::new();
    for (rel, _) in EXPECTED_ALGORITHM_SHAPES {
        let info = graph
            .files
            .get(*rel)
            .ok_or_else(|| Refusal(format!("missing source file: {rel}")))?;
        let shape = shape_hash(&info.root, Numbers::Exact)?;
        out.push_str(&format!("{rel}\t{shape}\n"));
    }
    for (rel, _) in EXPECTED_CONSTANT_SHAPES {
        let info = graph
            .files
            .get(*rel)
            .ok_or_else(|| Refusal(format!("missing source file: {rel}")))?;
        let shape = shape_hash(&info.root, Numbers::Placeholder)?;
        out.push_str(&format!("{rel}\t{shape}\n"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_literals_are_strict_and_unicode_bounded() {
        assert_eq!(parse_number("0x0300").unwrap(), 0x300);
        assert_eq!(parse_number("1_000").unwrap(), 1000);
        assert_eq!(parse_number("0x10ffff").unwrap(), 0x10ffff);
        assert!(parse_number("0X110000").is_err());
        assert!(parse_number("-1").is_err());
        assert!(parse_number("1.0").is_err());
    }

    #[test]
    fn canonical_shape_ignores_comments_and_placeholders_numbers() {
        let comment = AstNode {
            kind: "comment".to_string(),
            named: true,
            field: None,
            start_line: 1,
            text: Some("// docs".to_string()),
            children: Vec::new(),
            has_error: false,
        };
        let number = |raw: &str| AstNode {
            kind: "number".to_string(),
            named: true,
            field: None,
            start_line: 2,
            text: Some(raw.to_string()),
            children: Vec::new(),
            has_error: false,
        };
        let first = AstNode {
            kind: "program".to_string(),
            named: true,
            field: None,
            start_line: 1,
            text: None,
            children: vec![comment.clone(), number("1")],
            has_error: false,
        };
        let second = AstNode {
            kind: "program".to_string(),
            named: true,
            field: None,
            start_line: 1,
            text: None,
            children: vec![comment, number("2")],
            has_error: false,
        };
        assert_eq!(
            canonical(&first, Numbers::Exact),
            canonical(&first, Numbers::Exact)
        );
        assert_ne!(
            canonical(&first, Numbers::Exact),
            canonical(&second, Numbers::Exact)
        );
        assert_eq!(
            canonical(&first, Numbers::Placeholder),
            canonical(&second, Numbers::Placeholder)
        );
    }
}
