//! Rust generator for the reviewed diff layout width helpers.
//!
//! The input is the pinned TypeScript dependency closure under
//! `mods/diff/hooks/views/layout/{cell-width,charged-width}`.  Sources are
//! parsed with the TypeScript tree-sitter grammar.  Import/export bindings,
//! call/reference edges, constant tables and algorithm shapes are derived from
//! syntax trees; anything outside the reviewed shape fails closed before any
//! output file is written.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tree_sitter::{Node, Parser};

const DEFAULT_SOURCE: &str = "/tmp/opencode/claude-code-bench/mods/diff/hooks/views/layout";
const REVISION: &str = "c0b4966359f4063b7c3fbf190e8fa3aa31c10c60";
const TREE_SITTER_VERSION: &str = "0.24.7";
const TS_GRAMMAR_VERSION: &str = "0.23.2";

const ROOTS: &[&str] = &[
    "cell-width/cell-width.ts",
    "cell-width/index.ts",
    "charged-width/charged-width.ts",
    "charged-width/index.ts",
];

const EXPECTED_TARGETS: &[(&str, &str, &str)] = &[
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
    (
        "charged-width/charged-width.ts",
        "cellWidth",
        "cell-width/cell-width.ts",
    ),
];

const EXPECTED_IMPORTS: &[(&str, &[(&str, &str)])] = &[
    (
        "cell-width/cell-width.ts",
        &[
            ("FIRST_WIDE_POINT", "./first-wide-point"),
            ("WIDE_RANGES", "./wide-ranges"),
            ("ZERO_WIDTH_RANGES", "./zero-width-ranges"),
        ],
    ),
    (
        "charged-width/charged-width.ts",
        &[("cellWidth", "../cell-width")],
    ),
];

type ExpectedFunction = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);

const EXPECTED_FUNCTIONS: &[ExpectedFunction] = &[
    (
        "cell-width/cell-width.ts",
        "cellWidth",
        &[("text", "string")],
    ),
    (
        "charged-width/charged-width.ts",
        "chargedWidth",
        &[("text", "string")],
    ),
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
    (
        "charged-width/index.ts",
        &["charged-width/charged-width.ts"],
    ),
];

const EXPECTED_ALGORITHM_SHAPES: &[(&str, &str)] = &[
    (
        "cell-width/cell-width.ts",
        "683ed31f8c18d04e0ab24f3a0ab91b3a92cc1fd491af07ed415221c0b8c4df93",
    ),
    (
        "charged-width/charged-width.ts",
        "aac906ef6d5c219d3ea47ad66dfdd1778d4603bc35d414b486310bf79cf4b35b",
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

fn expected_files() -> Vec<&'static str> {
    let mut files = BTreeSet::new();
    for (file, _, _) in EXPECTED_FUNCTIONS {
        files.insert(*file);
    }
    for (file, _, _) in EXPECTED_CONSTANTS {
        files.insert(*file);
    }
    for (file, _) in EXPECTED_REEXPORTS {
        files.insert(*file);
    }
    files.into_iter().collect()
}

type Result<T> = std::result::Result<T, String>;

fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

fn sha256_text(text: &str) -> String {
    sha256_bytes(text.as_bytes())
}

fn text_of(node: Node, src: &[u8]) -> Result<String> {
    std::str::from_utf8(&src[node.start_byte()..node.end_byte()])
        .map(|text| text.to_string())
        .map_err(|error| format!("non-UTF-8 source span: {error}"))
}

#[derive(Clone, Copy)]
enum NumberMode {
    Exact,
    Placeholder,
}

fn canonical(node: Node, src: &[u8], numbers: NumberMode) -> Result<Option<String>> {
    if node.kind() == "comment" {
        return Ok(None);
    }
    if node.kind() == "number" {
        return match numbers {
            NumberMode::Placeholder => Ok(Some("number:<n>".into())),
            NumberMode::Exact => Ok(Some(format!("number:{}", text_of(node, src)?))),
        };
    }
    if node.child_count() == 0 {
        return Ok(Some(format!("{}:{}", node.kind(), text_of(node, src)?)));
    }
    let mut parts = Vec::new();
    for index in 0..node.child_count() {
        let child = node
            .child(index)
            .ok_or_else(|| "missing syntax child".to_string())?;
        if let Some(part) = canonical(child, src, numbers)? {
            let field = node.field_name_for_child(index as u32);
            match field {
                Some(name) => parts.push(format!("{name}={part}")),
                None => parts.push(part),
            }
        }
    }
    Ok(Some(format!("{}({})", node.kind(), parts.join(","))))
}

fn shape_hash(node: Node, src: &[u8], numbers: NumberMode) -> Result<String> {
    let signature =
        canonical(node, src, numbers)?.ok_or_else(|| "empty syntax tree".to_string())?;
    Ok(sha256_text(&signature))
}

fn named_children(node: Node) -> Vec<Node> {
    let mut children = Vec::new();
    for index in 0..node.child_count() {
        if let Some(child) = node.child(index) {
            if child.is_named() {
                children.push(child);
            }
        }
    }
    children
}

fn parse_source_string(node: Option<Node>, src: &[u8]) -> Result<String> {
    let node = node.ok_or_else(|| "missing module specifier".to_string())?;
    if node.kind() != "string" {
        return Err("module specifier is not a plain string literal".into());
    }
    let fragments: Vec<Node> = named_children(node)
        .into_iter()
        .filter(|child| child.kind() == "string_fragment")
        .collect();
    if fragments.len() != 1 {
        return Err("module specifier must be one plain string fragment (no escapes)".into());
    }
    let value = text_of(fragments[0], src)?;
    if value.is_empty()
        || !value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '/' | '_' | '-'))
    {
        return Err(format!("unsupported module specifier: {value:?}"));
    }
    Ok(value)
}

fn parse_number(raw: &str) -> Result<u32> {
    let clean = raw.replace('_', "");
    if clean.is_empty() {
        return Err(format!("unsupported numeric literal: {raw:?}"));
    }
    let (digits, radix) = if let Some(rest) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        (rest, 16u32)
    } else {
        (clean.as_str(), 10u32)
    };
    if digits.is_empty()
        || !digits.chars().all(|ch| match radix {
            16 => ch.is_ascii_hexdigit(),
            _ => ch.is_ascii_digit(),
        })
    {
        return Err(format!("unsupported numeric literal: {raw:?}"));
    }
    let value = u32::from_str_radix(digits, radix)
        .map_err(|_| format!("unsupported numeric literal: {raw:?}"))?;
    if value > 0x10ffff {
        return Err(format!("numeric literal outside Unicode range: {raw:?}"));
    }
    Ok(value)
}

#[derive(Clone)]
struct Import {
    bindings: Vec<String>,
    source: String,
    resolved: Option<String>,
    line: usize,
}

#[derive(Clone)]
struct Reexport {
    source: String,
    resolved: Option<String>,
    line: usize,
}

#[derive(Clone)]
struct FunctionExport {
    params: Vec<(String, String)>,
    span: (usize, usize),
    shape: String,
}

#[derive(Clone)]
enum ConstantValue {
    Scalar(u32),
    Pairs(Vec<(u32, u32)>),
}

#[derive(Clone)]
struct ConstantExport {
    value: ConstantValue,
    shape: String,
}

#[derive(Clone, Default)]
struct FileInfo {
    sha256: String,
    bytes: usize,
    imports: Vec<Import>,
    reexports: Vec<Reexport>,
    functions: BTreeMap<String, FunctionExport>,
    constants: BTreeMap<String, ConstantExport>,
    barrel_default_self: bool,
    raw_call_edges: Vec<(String, String, String)>,
    raw_reference_edges: Vec<(String, String, String)>,
    call_edges: Vec<(String, String, String)>,
    reference_edges: Vec<(String, String, String)>,
}

struct Graph {
    root: PathBuf,
    files: BTreeMap<String, FileInfo>,
}

impl Graph {
    fn new(root: &Path) -> Result<Self> {
        let root = root
            .canonicalize()
            .map_err(|error| format!("cannot resolve source root {}: {error}", root.display()))?;
        if !root.is_dir() {
            return Err(format!(
                "source root is not a directory: {}",
                root.display()
            ));
        }
        Ok(Self {
            root,
            files: BTreeMap::new(),
        })
    }

    fn resolve_module(&self, from_rel: &str, specifier: &str) -> Result<String> {
        if !specifier.starts_with('.') {
            return Err(format!("non-relative import {specifier:?} in {from_rel}"));
        }
        let base = self
            .root
            .join(from_rel)
            .parent()
            .ok_or_else(|| format!("bad module path {from_rel}"))?
            .join(specifier);
        let mut candidates = Vec::new();
        if specifier.ends_with(".js") {
            candidates.push(base.with_extension("ts"));
        }
        candidates.push(base.clone());
        candidates.push(base.with_extension("ts"));
        for candidate in candidates {
            if candidate.is_file() {
                return self.rel(&candidate);
            }
            if candidate.is_dir() && candidate.join("index.ts").is_file() {
                return self.rel(&candidate.join("index.ts"));
            }
        }
        Err(format!(
            "cannot resolve module {specifier:?} from {from_rel}"
        ))
    }

    fn rel(&self, path: &Path) -> Result<String> {
        let canonical = path
            .canonicalize()
            .map_err(|error| format!("cannot resolve {}: {error}", path.display()))?;
        canonical
            .strip_prefix(&self.root)
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .map_err(|_| format!("module escapes source root: {}", path.display()))
    }

    fn parse_file(&mut self, rel: &str) -> Result<()> {
        if self.files.contains_key(rel) {
            return Ok(());
        }
        let path = self.root.join(rel);
        if !path.is_file() {
            return Err(format!("missing source file: {rel}"));
        }
        let src = fs::read(&path).map_err(|error| format!("read {rel}: {error}"))?;
        std::str::from_utf8(&src)
            .map_err(|error| format!("source is not UTF-8: {rel}: {error}"))?;
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            .map_err(|error| format!("cannot load TypeScript grammar: {error}"))?;
        let tree = parser
            .parse(&src, None)
            .ok_or_else(|| format!("parser returned no tree for {rel}"))?;
        let root = tree.root_node();
        if root.has_error() {
            return Err(format!("syntax error in {rel}"));
        }
        let mut info = FileInfo {
            sha256: sha256_bytes(&src),
            bytes: src.len(),
            ..FileInfo::default()
        };
        for index in 0..root.child_count() {
            let node = root
                .child(index)
                .ok_or_else(|| format!("missing top-level child in {rel}"))?;
            if node.kind() == "comment" {
                continue;
            }
            match node.kind() {
                "import_statement" => read_import(&mut info, node, &src, rel)?,
                "export_statement" => read_export(&mut info, node, &src, rel)?,
                other => {
                    return Err(format!(
                        "unsupported top-level statement {other:?} in {rel}"
                    ));
                }
            }
        }
        // Shape hashes are computed after parsing the file's exact tree.
        for function in info.functions.values_mut() {
            function.shape = shape_hash(root, &src, NumberMode::Exact)?;
        }
        for (name, constant) in info.constants.iter_mut() {
            constant.shape = shape_hash(root, &src, NumberMode::Placeholder)?;
            if matches!(constant.value, ConstantValue::Pairs(_)) && name.is_empty() {
                return Err("empty constant name".into());
            }
        }
        // Collect raw call/reference bindings to imported names.  Targets are
        // resolved through the dependency graph after discovery.
        let imported: HashMap<String, (String, String)> =
            info.imports
                .iter()
                .flat_map(|import| {
                    import.bindings.iter().map(move |binding| {
                        (binding.clone(), (import.source.clone(), binding.clone()))
                    })
                })
                .collect();
        let functions: Vec<(String, FunctionExport)> = info
            .functions
            .iter()
            .map(|(name, export)| (name.clone(), export.clone()))
            .collect();
        for (name, export) in functions {
            let declaration = find_node(root, export.span.0, export.span.1)
                .ok_or_else(|| format!("lost function declaration for {name} in {rel}"))?;
            let mut calls = BTreeSet::new();
            let mut refs = BTreeSet::new();
            walk_edges(declaration, &src, &name, &imported, &mut calls, &mut refs)?;
            info.raw_call_edges = calls.into_iter().collect();
            info.raw_reference_edges = refs.into_iter().collect();
        }
        self.files.insert(rel.to_string(), info);
        Ok(())
    }

    fn resolve_symbol(&self, module_rel: &str, symbol: &str) -> Result<(String, String)> {
        self.resolve_symbol_inner(module_rel, symbol, &mut BTreeSet::new())
    }

    fn resolve_symbol_inner(
        &self,
        module_rel: &str,
        symbol: &str,
        seen: &mut BTreeSet<(String, String)>,
    ) -> Result<(String, String)> {
        let key = (module_rel.to_string(), symbol.to_string());
        if !seen.insert(key.clone()) {
            return Err(format!(
                "cyclic export resolution for {module_rel}#{symbol}"
            ));
        }
        let info = self
            .files
            .get(module_rel)
            .ok_or_else(|| format!("missing module {module_rel}"))?;
        if info.functions.contains_key(symbol) {
            return Ok((module_rel.to_string(), "function".into()));
        }
        if info.constants.contains_key(symbol) {
            return Ok((module_rel.to_string(), "constant".into()));
        }
        let mut matches = Vec::new();
        let mut last_error = None;
        for reexport in &info.reexports {
            let target = reexport
                .resolved
                .as_ref()
                .ok_or_else(|| format!("unresolved re-export in {module_rel}"))?;
            match self.resolve_symbol_inner(target, symbol, seen) {
                Ok(found) => matches.push(found),
                Err(error) if error.contains("is not exported") => last_error = Some(error),
                Err(error) => return Err(error),
            }
        }
        match matches.len() {
            0 => Err(last_error
                .unwrap_or_else(|| format!("symbol {symbol} is not exported by {module_rel}"))),
            1 => Ok(matches.remove(0)),
            _ => Err(format!("ambiguous re-export of {symbol} from {module_rel}")),
        }
    }

    fn discover(&mut self) -> Result<()> {
        let mut queue: VecDeque<String> = ROOTS.iter().map(|s| s.to_string()).collect();
        while let Some(rel) = queue.pop_front() {
            self.parse_file(&rel)?;
            let info = self.files.get(&rel).unwrap().clone();
            for import in &info.imports {
                let target = self.resolve_module(&rel, &import.source)?;
                if let Some(entry) = self.files.get_mut(&rel) {
                    for import_entry in entry.imports.iter_mut() {
                        if import_entry.source == import.source {
                            import_entry.resolved = Some(target.clone());
                        }
                    }
                }
                if !self.files.contains_key(&target) {
                    queue.push_back(target);
                }
            }
            for reexport in &info.reexports {
                let target = self.resolve_module(&rel, &reexport.source)?;
                if let Some(entry) = self.files.get_mut(&rel) {
                    for reexport_entry in entry.reexports.iter_mut() {
                        if reexport_entry.source == reexport.source {
                            reexport_entry.resolved = Some(target.clone());
                        }
                    }
                }
                if !self.files.contains_key(&target) {
                    queue.push_back(target);
                }
            }
        }
        let expected: Vec<&str> = expected_files();
        let actual: Vec<&str> = self.files.keys().map(String::as_str).collect();
        if actual != expected {
            let extra: Vec<&str> = actual
                .iter()
                .copied()
                .filter(|file| !expected.contains(file))
                .collect();
            let missing: Vec<&str> = expected
                .iter()
                .copied()
                .filter(|file| !self.files.contains_key(*file))
                .collect();
            return Err(format!(
                "source graph closure changed (extra={extra:?}, missing={missing:?})"
            ));
        }
        // Resolve raw call/reference edges through the completed import graph.
        let keys: Vec<String> = self.files.keys().cloned().collect();
        type ResolvedEdges = (
            String,
            Vec<(String, String, String)>,
            Vec<(String, String, String)>,
        );
        let mut resolved_edges: Vec<ResolvedEdges> = Vec::new();
        for rel in &keys {
            let info = self.files.get(rel).unwrap();
            let mut calls = Vec::new();
            let mut refs = Vec::new();
            for (function, via, source) in &info.raw_call_edges {
                let import = info
                    .imports
                    .iter()
                    .find(|import| import.source == *source && import.bindings.contains(via))
                    .ok_or_else(|| format!("lost import {via} from {source} in {rel}"))?;
                let target = import
                    .resolved
                    .as_ref()
                    .ok_or_else(|| format!("unresolved import {source} in {rel}"))?;
                let (symbol_file, _) = self.resolve_symbol(target, via)?;
                calls.push((function.clone(), via.clone(), symbol_file));
            }
            for (function, via, source) in &info.raw_reference_edges {
                let import = info
                    .imports
                    .iter()
                    .find(|import| import.source == *source && import.bindings.contains(via))
                    .ok_or_else(|| format!("lost import {via} from {source} in {rel}"))?;
                let target = import
                    .resolved
                    .as_ref()
                    .ok_or_else(|| format!("unresolved import {source} in {rel}"))?;
                let (symbol_file, _) = self.resolve_symbol(target, via)?;
                refs.push((function.clone(), via.clone(), symbol_file));
            }
            calls.sort();
            calls.dedup();
            refs.sort();
            refs.dedup();
            resolved_edges.push((rel.clone(), calls, refs));
        }
        for (rel, calls, refs) in resolved_edges {
            let info = self.files.get_mut(&rel).unwrap();
            info.call_edges = calls;
            info.reference_edges = refs;
        }
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        for rel in expected_files() {
            let info = self
                .files
                .get(rel)
                .ok_or_else(|| format!("missing reviewed file {rel}"))?;
            let mut pairs = Vec::new();
            for import in &info.imports {
                let resolved = import
                    .resolved
                    .as_ref()
                    .ok_or_else(|| format!("unresolved import {} in {rel}", import.source))?;
                for binding in &import.bindings {
                    pairs.push((binding.clone(), import.source.clone()));
                    let (target_rel, _kind) = self.resolve_symbol(resolved, binding)?;
                    let expected = EXPECTED_TARGETS
                        .iter()
                        .find(|(from, name, _)| *from == rel && *name == binding)
                        .map(|(_, _, target)| *target);
                    match expected {
                        Some(target) if target == target_rel => {}
                        Some(target) => {
                            return Err(format!(
                                "unexpected import {binding} in {rel} resolves to {target_rel}, expected {target}"
                            ));
                        }
                        None => {
                            return Err(format!(
                                "unexpected import {binding} in {rel} resolves to {target_rel}"
                            ));
                        }
                    }
                }
            }
            let expected_pairs: Vec<(String, String)> = EXPECTED_IMPORTS
                .iter()
                .find(|(file, _)| *file == rel)
                .map(|(_, pairs)| {
                    pairs
                        .iter()
                        .map(|(binding, source)| (binding.to_string(), source.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            if pairs != expected_pairs {
                return Err(format!(
                    "imports changed in {rel}: expected {expected_pairs:?}, found {pairs:?}"
                ));
            }
            let targets: Vec<String> = info
                .reexports
                .iter()
                .map(|reexport| {
                    reexport
                        .resolved
                        .clone()
                        .ok_or_else(|| format!("unresolved re-export in {rel}"))
                })
                .collect::<Result<Vec<_>>>()?;
            match EXPECTED_REEXPORTS.iter().find(|(file, _)| *file == rel) {
                Some((_, expected)) => {
                    let expected: Vec<String> =
                        expected.iter().map(|item| item.to_string()).collect();
                    if targets != expected {
                        return Err(format!(
                            "re-exports changed in {rel}: expected {expected:?}, found {targets:?}"
                        ));
                    }
                    if !info.barrel_default_self {
                        return Err(format!("barrel {rel} lost its default self export"));
                    }
                }
                None => {
                    if !info.reexports.is_empty() || info.barrel_default_self {
                        return Err(format!("unexpected barrel export in {rel}"));
                    }
                }
            }
            if let Some((_, name, params)) =
                EXPECTED_FUNCTIONS.iter().find(|(file, _, _)| *file == rel)
            {
                if info.functions.len() != 1 || !info.functions.contains_key(*name) {
                    return Err(format!(
                        "exports changed in {rel}: expected [{name}], found {:?}",
                        info.functions.keys().collect::<Vec<_>>()
                    ));
                }
                let export = &info.functions[*name];
                let expected_params: Vec<(String, String)> = params
                    .iter()
                    .map(|(param, ty)| (param.to_string(), ty.to_string()))
                    .collect();
                if export.params != expected_params {
                    return Err(format!(
                        "signature changed for {name}: expected {expected_params:?}, found {:?}",
                        export.params
                    ));
                }
                if !info.constants.is_empty() {
                    return Err(format!("unexpected constant export in {rel}"));
                }
                let expected_shape = EXPECTED_ALGORITHM_SHAPES
                    .iter()
                    .find(|(file, _)| *file == rel)
                    .map(|(_, shape)| *shape)
                    .unwrap();
                if export.shape != expected_shape {
                    return Err(format!(
                        "unsupported algorithm change in {rel}: syntax-tree shape sha256={} != reviewed {expected_shape}",
                        export.shape
                    ));
                }
            } else if let Some((_, name, kind)) =
                EXPECTED_CONSTANTS.iter().find(|(file, _, _)| *file == rel)
            {
                if info.constants.len() != 1 || !info.constants.contains_key(*name) {
                    return Err(format!(
                        "exports changed in {rel}: expected [{name}], found {:?}",
                        info.constants.keys().collect::<Vec<_>>()
                    ));
                }
                let export = &info.constants[*name];
                let expected_shape = EXPECTED_CONSTANT_SHAPES
                    .iter()
                    .find(|(file, _)| *file == rel)
                    .map(|(_, shape)| *shape)
                    .unwrap();
                if export.shape != expected_shape {
                    return Err(format!(
                        "unsupported constant shape in {rel}: syntax-tree shape sha256={} != reviewed {expected_shape}",
                        export.shape
                    ));
                }
                let matches_kind = matches!(
                    (&export.value, *kind),
                    (ConstantValue::Scalar(_), "scalar") | (ConstantValue::Pairs(_), "pairs")
                );
                if !matches_kind {
                    return Err(format!("constant {name} has wrong data shape"));
                }
            } else if !info.functions.is_empty() || !info.constants.is_empty() {
                return Err(format!("unexpected exports in {rel}"));
            }
        }
        Ok(())
    }

    fn constants(&self) -> BTreeMap<String, ConstantValue> {
        let mut values = BTreeMap::new();
        for (_, name, _) in EXPECTED_CONSTANTS {
            for info in self.files.values() {
                if let Some(export) = info.constants.get(*name) {
                    values.insert((*name).to_string(), export.value.clone());
                }
            }
        }
        values
    }

    fn graph_json(&self) -> Result<Value> {
        let mut files = Vec::new();
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        for (rel, info) in &self.files {
            files.push(json!({
                "path": rel,
                "sha256": info.sha256,
                "bytes": info.bytes,
            }));
            nodes.push(json!({
                "id": format!("file:{rel}"),
                "kind": "file",
                "path": rel,
            }));
            for (name, export) in &info.functions {
                nodes.push(json!({
                    "id": format!("symbol:{rel}#{name}"),
                    "kind": "function",
                    "file": rel,
                    "name": name,
                    "params": export.params.iter().map(|(n, t)| json!({"name": n, "type": t})).collect::<Vec<_>>(),
                    "shape_sha256": export.shape,
                }));
            }
            for (name, export) in &info.constants {
                let value = match &export.value {
                    ConstantValue::Scalar(value) => json!(value),
                    ConstantValue::Pairs(pairs) => json!(pairs
                        .iter()
                        .map(|(low, high)| json!([low, high]))
                        .collect::<Vec<_>>()),
                };
                nodes.push(json!({
                    "id": format!("symbol:{rel}#{name}"),
                    "kind": "constant",
                    "file": rel,
                    "name": name,
                    "value": value,
                    "shape_sha256": export.shape,
                }));
            }
            for (import_index, import) in info.imports.iter().enumerate() {
                let target = import
                    .resolved
                    .as_ref()
                    .ok_or_else(|| format!("unresolved import in {rel}"))?;
                for (binding_index, binding) in import.bindings.iter().enumerate() {
                    let (symbol_file, _) = self.resolve_symbol(target, binding)?;
                    edges.push(json!({
                        "from": format!("file:{rel}"),
                        "to": format!("file:{target}"),
                        "kind": "import",
                        "binding": binding,
                        "specifier": import.source,
                        "line": import.line,
                        "order": [import_index, 0, binding_index],
                    }));
                    edges.push(json!({
                        "from": format!("file:{rel}"),
                        "to": format!("symbol:{symbol_file}#{binding}"),
                        "kind": "import-symbol",
                        "binding": binding,
                        "line": import.line,
                        "order": [import_index, 1, binding_index],
                    }));
                }
            }
            for (index, reexport) in info.reexports.iter().enumerate() {
                let target = reexport
                    .resolved
                    .as_ref()
                    .ok_or_else(|| format!("unresolved re-export in {rel}"))?;
                edges.push(json!({
                    "from": format!("file:{rel}"),
                    "to": format!("file:{target}"),
                    "kind": "reexport",
                    "specifier": reexport.source,
                    "line": reexport.line,
                    "order": [index, 0, 0],
                }));
            }
            for (index, (function, via, target_file)) in info.call_edges.iter().enumerate() {
                edges.push(json!({
                    "from": format!("symbol:{rel}#{function}"),
                    "to": format!("symbol:{target_file}#{via}"),
                    "kind": "call",
                    "via": via,
                    "order": [index, 0, 0],
                }));
            }
            for (index, (function, via, target_file)) in info.reference_edges.iter().enumerate() {
                edges.push(json!({
                    "from": format!("symbol:{rel}#{function}"),
                    "to": format!("symbol:{target_file}#{via}"),
                    "kind": "reference",
                    "via": via,
                    "order": [index, 0, 0],
                }));
            }
        }
        nodes.sort_by(|left, right| {
            left["id"]
                .as_str()
                .unwrap_or("")
                .cmp(right["id"].as_str().unwrap_or(""))
        });
        edges.sort_by_key(|edge| {
            (
                edge["from"].as_str().unwrap_or("").to_string(),
                edge["kind"].as_str().unwrap_or("").to_string(),
                edge["to"].as_str().unwrap_or("").to_string(),
                edge["binding"]
                    .as_str()
                    .or_else(|| edge["via"].as_str())
                    .unwrap_or("")
                    .to_string(),
                edge["line"].as_u64().unwrap_or(0),
                edge["order"].clone().to_string(),
            )
        });
        for edge in edges.iter_mut() {
            if let Some(object) = edge.as_object_mut() {
                object.remove("order");
            }
        }
        let mut graph = json!({
            "schema": "claude-code-bench.layout-graph/1",
            "revision": REVISION,
            "source_root": "mods/diff/hooks/views/layout",
            "roots": ROOTS,
            "parser": {
                "tree_sitter": TREE_SITTER_VERSION,
                "tree_sitter_typescript": TS_GRAMMAR_VERSION,
            },
            "files": files,
            "nodes": nodes,
            "edges": edges,
        });
        let digest = sha256_text(&serde_json::to_string(&graph).map_err(|e| e.to_string())?);
        graph
            .as_object_mut()
            .unwrap()
            .insert("digest_sha256".into(), json!(digest));
        Ok(graph)
    }
}

fn read_import(info: &mut FileInfo, node: Node, src: &[u8], rel: &str) -> Result<()> {
    let mut clause = None;
    for index in 0..node.child_count() {
        if let Some(child) = node.child(index) {
            if child.kind() == "import_clause" {
                clause = Some(child);
                break;
            }
        }
    }
    let source = node.child_by_field_name("source");
    let clause = clause.ok_or_else(|| format!("side-effect import unsupported in {rel}"))?;
    let named = named_children(clause);
    if named.len() != 1 || named[0].kind() != "named_imports" {
        return Err(format!("only named imports are supported in {rel}"));
    }
    let specifier = parse_source_string(source, src)?;
    let mut bindings = Vec::new();
    for specifier_node in named_children(named[0]) {
        if specifier_node.kind() != "import_specifier" {
            return Err(format!(
                "unexpected import child {:?} in {rel}",
                specifier_node.kind()
            ));
        }
        let name = specifier_node
            .child_by_field_name("name")
            .filter(|node| node.kind() == "identifier")
            .ok_or_else(|| format!("bad import binding in {rel}"))?;
        if specifier_node.child_by_field_name("alias").is_some() {
            return Err(format!("aliased imports unsupported in {rel}"));
        }
        bindings.push(text_of(name, src)?);
    }
    if bindings.is_empty() {
        return Err(format!("empty import in {rel}"));
    }
    info.imports.push(Import {
        bindings,
        source: specifier,
        resolved: None,
        line: node.start_position().row + 1,
    });
    Ok(())
}

fn read_export(info: &mut FileInfo, node: Node, src: &[u8], rel: &str) -> Result<()> {
    let declaration = node.child_by_field_name("declaration");
    let source = node.child_by_field_name("source");
    let mut has_namespace = false;
    for index in 0..node.child_count() {
        if let Some(child) = node.child(index) {
            if child.kind() == "namespace_export" {
                has_namespace = true;
            }
        }
    }
    if let Some(declaration) = declaration {
        if source.is_some() || has_namespace {
            return Err(format!("unsupported combined export in {rel}"));
        }
        match declaration.kind() {
            "function_declaration" => {
                let name_node = declaration
                    .child_by_field_name("name")
                    .filter(|node| node.kind() == "identifier")
                    .ok_or_else(|| format!("bad function name in {rel}"))?;
                let name = text_of(name_node, src)?;
                let params = function_params(declaration, src, rel)?;
                info.functions.insert(
                    name,
                    FunctionExport {
                        params,
                        span: (declaration.start_byte(), declaration.end_byte()),
                        shape: String::new(),
                    },
                );
            }
            "lexical_declaration" => {
                let specifiers = named_children(declaration);
                if specifiers.len() != 1 || specifiers[0].kind() != "variable_declarator" {
                    return Err(format!("constant export must be one declarator in {rel}"));
                }
                let declarator = specifiers[0];
                let name_node = declarator
                    .child_by_field_name("name")
                    .filter(|node| node.kind() == "identifier")
                    .ok_or_else(|| format!("bad constant export in {rel}"))?;
                let value_node = declarator
                    .child_by_field_name("value")
                    .ok_or_else(|| format!("bad constant export in {rel}"))?;
                let name = text_of(name_node, src)?;
                let expected_kind = EXPECTED_CONSTANTS
                    .iter()
                    .find(|(file, exported, _)| *file == rel && *exported == name)
                    .map(|(_, _, kind)| *kind)
                    .ok_or_else(|| format!("unexpected constant {name} in {rel}"))?;
                let value = match expected_kind {
                    "scalar" => {
                        let numbers = collect_numbers(value_node);
                        if numbers.len() != 1 {
                            return Err(format!("{name} must be one numeric literal"));
                        }
                        ConstantValue::Scalar(parse_number(&text_of(numbers[0], src)?)?)
                    }
                    "pairs" => {
                        if value_node.kind() != "array" {
                            return Err(format!("{name} must be an array of pairs"));
                        }
                        let mut pairs = Vec::new();
                        for child in named_children(value_node) {
                            if child.kind() != "array" {
                                return Err(format!("{name} elements must be [low, high] pairs"));
                            }
                            let pair_nodes = named_children(child);
                            if pair_nodes.len() != 2
                                || pair_nodes.iter().any(|node| node.kind() != "number")
                            {
                                return Err(format!("{name} elements must be [low, high] pairs"));
                            }
                            let low = parse_number(&text_of(pair_nodes[0], src)?)?;
                            let high = parse_number(&text_of(pair_nodes[1], src)?)?;
                            if low > high {
                                return Err(format!(
                                    "{name} range has low > high: {low:#x}..{high:#x}"
                                ));
                            }
                            pairs.push((low, high));
                        }
                        ConstantValue::Pairs(pairs)
                    }
                    _ => return Err(format!("unknown constant kind for {name}")),
                };
                info.constants.insert(
                    name,
                    ConstantExport {
                        value,
                        shape: String::new(),
                    },
                );
            }
            other => {
                return Err(format!(
                    "unsupported exported declaration {other:?} in {rel}"
                ));
            }
        }
        return Ok(());
    }
    let source = source.ok_or_else(|| format!("unsupported export form in {rel}"))?;
    let specifier = parse_source_string(Some(source), src)?;
    if has_namespace {
        let mut namespace = None;
        for index in 0..node.child_count() {
            if let Some(child) = node.child(index) {
                if child.kind() == "namespace_export" {
                    namespace = Some(child);
                    break;
                }
            }
        }
        let namespace = namespace.ok_or_else(|| format!("bad namespace export in {rel}"))?;
        let named = named_children(namespace);
        let name = named.first().map(|node| text_of(*node, src)).transpose()?;
        if name.as_deref() != Some("default") || specifier != "." {
            return Err(format!(
                "only 'export * as default from .' is supported in barrel {rel}"
            ));
        }
        info.barrel_default_self = true;
        return Ok(());
    }
    for index in 0..node.child_count() {
        if let Some(child) = node.child(index) {
            if child.kind() == "export_clause" {
                return Err(format!("named re-export clause unsupported in {rel}"));
            }
        }
    }
    info.reexports.push(Reexport {
        source: specifier,
        resolved: None,
        line: node.start_position().row + 1,
    });
    Ok(())
}

fn function_params(function: Node, src: &[u8], rel: &str) -> Result<Vec<(String, String)>> {
    let params_node = function
        .child_by_field_name("parameters")
        .filter(|node| node.kind() == "formal_parameters")
        .ok_or_else(|| format!("unsupported parameters in {rel}"))?;
    let mut params = Vec::new();
    for param in named_children(params_node) {
        if param.kind() != "required_parameter" {
            return Err(format!(
                "unsupported parameter node {:?} in {rel}",
                param.kind()
            ));
        }
        let pattern = param
            .child_by_field_name("pattern")
            .filter(|node| node.kind() == "identifier")
            .ok_or_else(|| format!("unsupported parameter in {rel}"))?;
        let type_annotation = param
            .child_by_field_name("type")
            .filter(|node| node.kind() == "type_annotation" && node.named_child_count() > 0)
            .ok_or_else(|| format!("missing parameter type in {rel}"))?;
        let type_node = type_annotation
            .named_child(0)
            .ok_or_else(|| format!("missing parameter type in {rel}"))?;
        if type_node.kind() != "predefined_type" {
            return Err(format!(
                "unsupported parameter type {:?} in {rel}",
                type_node.kind()
            ));
        }
        params.push((text_of(pattern, src)?, text_of(type_node, src)?));
    }
    Ok(params)
}

fn collect_numbers(node: Node) -> Vec<Node> {
    let mut found = Vec::new();
    fn visit<'a>(node: Node<'a>, found: &mut Vec<Node<'a>>) {
        if node.kind() == "number" {
            found.push(node);
        }
        for index in 0..node.child_count() {
            if let Some(child) = node.child(index) {
                visit(child, found);
            }
        }
    }
    visit(node, &mut found);
    found
}

fn find_node<'a>(node: Node<'a>, start: usize, end: usize) -> Option<Node<'a>> {
    if node.start_byte() == start && node.end_byte() == end {
        return Some(node);
    }
    if node.start_byte() > start || node.end_byte() < end {
        return None;
    }
    for index in 0..node.child_count() {
        if let Some(child) = node.child(index) {
            if let Some(found) = find_node(child, start, end) {
                return Some(found);
            }
        }
    }
    None
}

fn walk_edges(
    node: Node,
    src: &[u8],
    function: &str,
    imported: &HashMap<String, (String, String)>,
    calls: &mut BTreeSet<(String, String, String)>,
    refs: &mut BTreeSet<(String, String, String)>,
) -> Result<()> {
    if node.kind() == "call_expression" {
        if let Some(callee) = node.child_by_field_name("function") {
            if callee.kind() == "identifier" {
                let name = text_of(callee, src)?;
                if let Some((file, _)) = imported.get(&name) {
                    calls.insert((function.to_string(), name.clone(), file.clone()));
                }
            }
        }
    }
    if node.kind() == "identifier" {
        let name = text_of(node, src)?;
        let is_callee = node
            .parent()
            .map(|parent| {
                parent.kind() == "call_expression"
                    && parent
                        .child_by_field_name("function")
                        .map(|callee| callee.id() == node.id())
                        .unwrap_or(false)
            })
            .unwrap_or(false);
        if !is_callee {
            if let Some((file, _)) = imported.get(&name) {
                refs.insert((function.to_string(), name, file.clone()));
            }
        }
    }
    for index in 0..node.child_count() {
        if let Some(child) = node.child(index) {
            walk_edges(child, src, function, imported, calls, refs)?;
        }
    }
    Ok(())
}

fn render_rust(graph: &Graph) -> Result<String> {
    let constants = graph.constants();
    let first = match constants.get("FIRST_WIDE_POINT") {
        Some(ConstantValue::Scalar(value)) => *value,
        _ => return Err("missing FIRST_WIDE_POINT scalar".into()),
    };
    let wide = match constants.get("WIDE_RANGES") {
        Some(ConstantValue::Pairs(pairs)) => pairs.clone(),
        _ => return Err("missing WIDE_RANGES pairs".into()),
    };
    let zero = match constants.get("ZERO_WIDTH_RANGES") {
        Some(ConstantValue::Pairs(pairs)) => pairs.clone(),
        _ => return Err("missing ZERO_WIDTH_RANGES pairs".into()),
    };
    let cell_sha = graph
        .files
        .get("cell-width/cell-width.ts")
        .ok_or_else(|| "missing cell-width source".to_string())?
        .sha256
        .clone();
    let charged_sha = graph
        .files
        .get("charged-width/charged-width.ts")
        .ok_or_else(|| "missing charged-width source".to_string())?
        .sha256
        .clone();
    let graph_json = graph.graph_json()?;
    let digest = graph_json["digest_sha256"]
        .as_str()
        .ok_or_else(|| "missing graph digest".to_string())?;
    let mut out = String::new();
    out.push_str("// @generated by claude_bench/layout/rust/src/bin/generate.rs; do not edit.\n");
    out.push_str("// Source: mods/diff/hooks/views/layout/{cell-width,charged-width}\n");
    out.push_str(&format!("// cell-width.ts sha256: {cell_sha}\n"));
    out.push_str(&format!("// charged-width.ts sha256: {charged_sha}\n"));
    out.push_str(&format!("// TS graph digest sha256: {digest}\n"));
    out.push_str(&format!(
        "// Parser: tree-sitter {TREE_SITTER_VERSION} / tree-sitter-typescript {TS_GRAMMAR_VERSION}\n"
    ));
    out.push_str("//\n");
    out.push_str("// Pure helpers borrow UTF-16 code units (&[u16]) and decode surrogate\n");
    out.push_str("// pairs only when a high surrogate is followed by a low surrogate.\n");
    out.push_str("// Lone and reversed surrogates are processed as individual code points,\n");
    out.push_str("// matching JavaScript String iteration through codePointAt.\n\n");
    out.push_str("/// Lowest code point that needs a width table lookup.\n");
    out.push_str(&format!(
        "pub const FIRST_WIDE_POINT: u32 = 0x{first:04x};\n\n"
    ));
    out.push_str("/// Code point ranges drawn two cells wide by the terminal width model.\n");
    out.push_str("pub const WIDE_RANGES: &[(u32, u32)] = &[\n");
    for (low, high) in &wide {
        out.push_str(&format!("    (0x{low:04x}, 0x{high:04x}),\n"));
    }
    out.push_str("];\n\n");
    out.push_str("/// Code point ranges drawn in zero cells (combining marks, zero-width\n");
    out.push_str("/// spaces/joiners and variation selectors).\n");
    out.push_str("pub const ZERO_WIDTH_RANGES: &[(u32, u32)] = &[\n");
    for (low, high) in &zero {
        out.push_str(&format!("    (0x{low:04x}, 0x{high:04x}),\n"));
    }
    out.push_str("];\n\n");
    out.push_str(
        r#"#[inline]
fn decode_point(units: &[u16], at: usize) -> (u32, usize) {
    let first = units[at] as u32;
    if (0xd800..=0xdbff).contains(&first) && at + 1 < units.len() {
        let low = units[at + 1] as u32;
        if (0xdc00..=0xdfff).contains(&low) {
            return (0x10000 + ((first - 0xd800) << 10) + (low - 0xdc00), 2);
        }
    }
    (first, 1)
}

#[inline]
fn point_width(point: u32) -> usize {
    if point < FIRST_WIDE_POINT {
        return 1;
    }
    for &(low, high) in ZERO_WIDTH_RANGES {
        if point >= low && point <= high {
            return 0;
        }
    }
    for &(low, high) in WIDE_RANGES {
        if point >= low && point <= high {
            return 2;
        }
    }
    1
}

/// Terminal-cell width of a sanitized UTF-16 string: one per code point, two
/// for a wide one, none for a combining or zero-width one.  The input is
/// borrowed and no allocation or text conversion is performed.
#[inline]
pub fn cell_width(text: &[u16]) -> usize {
    let mut width = 0usize;
    let mut at = 0usize;
    while at < text.len() {
        let (point, step) = decode_point(text, at);
        at += step;
        width += point_width(point);
    }
    width
}

/// `chargedWidth`, but charging at least one cell per code point.  Borrows the
/// UTF-16 input and performs no allocation.
#[inline]
pub fn charged_width(text: &[u16]) -> usize {
    let mut charged = 0usize;
    let mut at = 0usize;
    while at < text.len() {
        let (point, step) = decode_point(text, at);
        at += step;
        charged += point_width(point).max(1);
    }
    charged
}
"#,
    );
    Ok(out)
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    let temp = path.with_extension(format!(
        "tmp.{}.{}",
        process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs::write(&temp, data).map_err(|error| format!("write {}: {error}", temp.display()))?;
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        format!("rename {}: {error}", path.display())
    })
}

fn run() -> Result<()> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut source = PathBuf::from(DEFAULT_SOURCE);
    let mut out = manifest.join("src/generated.rs");
    let mut graph_out = manifest.join("../results/graph.json");
    let mut check = false;
    let mut write_graph = true;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--source" => {
                source = PathBuf::from(
                    args.next()
                        .ok_or_else(|| "missing --source value".to_string())?,
                );
            }
            "--out" => {
                out = PathBuf::from(
                    args.next()
                        .ok_or_else(|| "missing --out value".to_string())?,
                );
            }
            "--graph-out" => {
                graph_out = PathBuf::from(
                    args.next()
                        .ok_or_else(|| "missing --graph-out value".to_string())?,
                );
            }
            "--check" => check = true,
            "--no-graph" => write_graph = false,
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    let mut graph = Graph::new(&source)?;
    graph.discover()?;
    graph.validate()?;
    let rendered = render_rust(&graph)?;
    let graph_json = graph.graph_json()?;
    let graph_text = serde_json::to_string_pretty(&graph_json).map_err(|e| e.to_string())? + "\n";
    let rendered_sha = sha256_text(&rendered);
    let graph_digest = graph_json["digest_sha256"]
        .as_str()
        .unwrap_or("")
        .to_string();
    if check {
        let existing = fs::read_to_string(&out)
            .map_err(|error| format!("stale generated output {}: {error}", out.display()))?;
        if existing != rendered {
            return Err(format!(
                "stale generated output {}: sha256 {} != regenerated {}",
                out.display(),
                sha256_text(&existing),
                rendered_sha
            ));
        }
        if write_graph {
            let existing_graph = fs::read_to_string(&graph_out).map_err(|error| {
                format!("stale graph evidence {}: {error}", graph_out.display())
            })?;
            if existing_graph != graph_text {
                return Err(format!(
                    "stale graph evidence {}: content differs from regenerated graph",
                    graph_out.display()
                ));
            }
        }
    } else {
        write_atomic(&out, rendered.as_bytes())?;
        if write_graph {
            write_atomic(&graph_out, graph_text.as_bytes())?;
        }
    }
    println!(
        "{}",
        json!({
            "status": "ok",
            "check": check,
            "source": source.display().to_string(),
            "out": out.display().to_string(),
            "generated_sha256": rendered_sha,
            "graph_digest_sha256": graph_digest,
            "files": graph.files.len(),
        })
    );
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("layout-generate: refused: {error}");
        process::exit(2);
    }
}
