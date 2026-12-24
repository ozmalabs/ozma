#!/usr/bin/env python3
"""Resolve J12 CPU-profile hotspots against the pinned Copilot app payload.

Run with the Ozagia virtual-environment interpreter, for example from the repo
root:

    ozagia/.venv/bin/python \
      ozma/scripts/intent_pilot/js_runner/j12/hotspots/extract.py

This script reads the completed profiling report and the pinned read-only
Copilot 1.0.63 app payload. It uses only the CPU-profile source positions from
``arms.*.cpu_profile.app_source_positions``; GC subtype labels are ignored.
Positions are resolved through Ozagia ``ozagia.index.js_bindings.parse`` with
CDP zero-based line-number and UTF-16 column correction.  A bounded structural
summary is sent to the Rust aggregator, which validates and emits sanitized
aggregate evidence.  No source snippets, prompts, credentials or user content
are retained or copied into the report.
"""

from __future__ import annotations

import argparse
import bisect
import hashlib
import json
import subprocess
from collections import Counter
from pathlib import Path
from typing import Any

try:
    from ozagia.index.js_bindings import parse as oz_parse
except Exception as error:  # pragma: no cover - interpreter dependency
    raise SystemExit(
        "run with ozagia/.venv/bin/python so Ozagia js_bindings.parse is "
        f"available: {error}"
    ) from error

HERE = Path(__file__).resolve().parent
DEFAULT_REPORT = HERE.parent / "profiling" / "results" / "j12_profiling_report.json"
DEFAULT_APP = Path(
    "/tmp/opencode/ozma-js-newer/node_modules/@github/copilot/app.js"
)
DEFAULT_BUILDER = HERE / "target" / "release" / "ozma-j12-hotspots"
DEFAULT_OUTPUT = HERE / "results" / "hotspots.json"

FACTS_SCHEMA = "ozma-js-j12-hotspots-facts/1"
REPORT_SCHEMA = "ozma-js-j12-hotspots-report/1"
PROFILING_SCHEMA = "ozma-js-j12-profiling-report/1"
PINNED_APP_SHA256 = (
    "4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03"
)
PINNED_APP_BYTES = 9_904_363

ARMS = ("loader_default", "loader_optimize")
POSITION_SOURCE = "arms.*.cpu_profile.app_source_positions"

REGION_TYPES = frozenset({
    "program",
    "statement_block",
    "function_declaration",
    "function_expression",
    "generator_function",
    "generator_function_declaration",
    "arrow_function",
    "method_definition",
    "class_declaration",
    "class",
})
FUNCTION_REGION_TYPES = frozenset({
    "function_declaration",
    "function_expression",
    "generator_function",
    "generator_function_declaration",
    "arrow_function",
    "method_definition",
})
LOOP_KINDS = frozenset({
    "for_statement",
    "for_in_statement",
    "while_statement",
    "do_statement",
})
ALLOCATION_KINDS = frozenset({
    "object",
    "array",
    "new_expression",
    "function_expression",
    "arrow_function",
    "generator_function",
    "template_string",
    "regex",
    "class",
})
NESTED_FUNCTION_KINDS = frozenset({
    "function_expression",
    "arrow_function",
    "generator_function",
})
MAX_REGION_NODES = 150_000
MAX_REGION_DEPTH = 256
MAX_REGION_BYTES = 2_000_000
MAX_CHAIN = 16

# Fixed API labels only.  Arbitrary source identifiers or property names are
# never retained in the facts or report.
BUILTIN_GLOBAL_CALLS = frozenset({
    "Object",
    "Array",
    "String",
    "Number",
    "Boolean",
    "BigInt",
    "Symbol",
    "parseInt",
    "parseFloat",
    "isNaN",
    "isFinite",
    "encodeURI",
    "encodeURIComponent",
    "decodeURI",
    "decodeURIComponent",
})
BUILTIN_MEMBERS: dict[str, frozenset[str]] = {
    "Object": frozenset({
        "assign", "create", "defineProperties", "defineProperty", "entries",
        "freeze", "fromEntries", "getOwnPropertyDescriptor",
        "getOwnPropertyDescriptors", "getOwnPropertyNames",
        "getOwnPropertySymbols", "getPrototypeOf", "hasOwn", "is",
        "isExtensible", "isFrozen", "isSealed", "keys", "preventExtensions",
        "seal", "setPrototypeOf", "values",
    }),
    "Array": frozenset({"from", "isArray", "of"}),
    "JSON": frozenset({"parse", "stringify"}),
    "Math": frozenset({
        "abs", "acos", "acosh", "asin", "asinh", "atan", "atan2", "atanh",
        "cbrt", "ceil", "clz32", "cos", "cosh", "exp", "expm1", "floor",
        "fround", "hypot", "imul", "log", "log10", "log1p", "log2", "max",
        "min", "pow", "random", "round", "sign", "sin", "sinh", "sqrt",
        "tan", "tanh", "trunc",
    }),
    "String": frozenset({"fromCharCode", "fromCodePoint", "raw"}),
    "Number": frozenset({
        "isFinite", "isInteger", "isNaN", "isSafeInteger", "parseFloat",
        "parseInt",
    }),
    "Promise": frozenset({"all", "allSettled", "any", "race", "reject", "resolve"}),
    "Reflect": frozenset({
        "apply", "construct", "defineProperty", "deleteProperty", "get",
        "getOwnPropertyDescriptor", "getPrototypeOf", "has", "isExtensible",
        "ownKeys", "preventExtensions", "set", "setPrototypeOf",
    }),
    "Date": frozenset({"now", "parse", "UTC"}),
    "Symbol": frozenset({"for", "keyFor"}),
    "Buffer": frozenset({
        "alloc", "allocUnsafe", "allocUnsafeSlow", "byteLength", "concat",
        "from", "isBuffer", "isEncoding",
    }),
    "console": frozenset({"debug", "error", "info", "log", "warn"}),
    "process": frozenset({"nextTick", "hrtime", "exit"}),
}
BUILTIN_NEW_CONSTRUCTORS = frozenset({
    "Object",
    "Array",
    "Function",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "RegExp",
    "Date",
    "Error",
    "TypeError",
    "RangeError",
    "SyntaxError",
    "ReferenceError",
    "Promise",
    "Buffer",
    "URL",
    "URLSearchParams",
    "Uint8Array",
    "Int8Array",
    "Uint16Array",
    "Int16Array",
    "Uint32Array",
    "Int32Array",
    "Float32Array",
    "Float64Array",
    "ArrayBuffer",
    "DataView",
    "TextEncoder",
    "TextDecoder",
})
DYNAMIC_NODE_CATEGORIES: dict[str, str] = {
    "with_statement": "with_statement",
    "subscript_expression": "computed_member_access",
    "spread_element": "spread_element",
    "template_substitution": "template_substitution",
    "assignment_expression": "assignment_expression",
    "augmented_assignment_expression": "augmented_assignment_expression",
    "update_expression": "update_expression",
    "try_statement": "try_statement",
    "catch_clause": "catch_clause",
    "finally_clause": "finally_clause",
    "await_expression": "await_expression",
    "yield_expression": "yield_expression",
    "delete_expression": "delete_expression",
    "throw_statement": "throw_statement",
    "computed_property_name": "computed_property_name",
    "optional_chain": "optional_chain",
}

SAFE_STRING_FORBIDDEN = (
    "/tmp",
    "/home",
    "/applications",
    "node_modules",
    "file://",
    "CTXMARK",
    "ENDREPLY",
    "const record_",
    "generate a sample",
    "SECRET_PROMPT",
    "DO_NOT_LEAK",
    "```",
    "function ",
    "const ",
    "let ",
)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def string_is_sanitized(text: str) -> bool:
    if len(text) > 500:
        return False
    if any(ord(ch) < 32 or ord(ch) == 127 for ch in text):
        return False
    if any(ch in text for ch in ("`", '"', "'", ";", "{", "}", "<", ">")):
        return False
    return not any(pattern in text for pattern in SAFE_STRING_FORBIDDEN)


def assert_sanitized(value: Any, label: str = "facts") -> None:
    if isinstance(value, str):
        if not string_is_sanitized(value):
            raise ValueError(f"unsanitized string in {label}")
    elif isinstance(value, dict):
        for key, item in value.items():
            if not isinstance(key, str) or not string_is_sanitized(key):
                raise ValueError(f"unsanitized key in {label}")
            assert_sanitized(item, label)
    elif isinstance(value, list):
        for item in value:
            assert_sanitized(item, label)


class SourceMap:
    """Byte, line and UTF-16 column mapping for a pinned UTF-8 source."""

    def __init__(self, data: bytes) -> None:
        self.data = data
        self.lines = data.split(b"\n")
        starts = [0]
        for index, byte in enumerate(data):
            if byte == 10:
                starts.append(index + 1)
        self.starts = starts
        self.text_lines: list[str] = []
        for number, raw in enumerate(self.lines):
            try:
                text = raw.decode("utf-8")
            except UnicodeDecodeError as error:
                raise ValueError(f"invalid UTF-8 on line {number + 1}") from error
            self.text_lines.append(text)

    def line_content(self, raw_line: int) -> str:
        if raw_line < 0 or raw_line >= len(self.text_lines):
            raise ValueError("line out of range")
        text = self.text_lines[raw_line]
        return text.removesuffix("\r")

    def resolve_report_position(self, line: int, column: int) -> dict[str, Any]:
        """Resolve report 1-based line and CDP+1 UTF-16 column to byte offset."""
        if line < 1 or column < 1:
            raise ValueError("line and column must be positive")
        raw_line = line - 1
        raw_col = column - 1
        content = self.line_content(raw_line)
        units = 0
        index = 0
        while units < raw_col and index < len(content):
            width = 2 if ord(content[index]) > 0xFFFF else 1
            if units + width > raw_col:
                raise ValueError("column falls inside a UTF-16 surrogate pair")
            units += width
            index += 1
        if units != raw_col:
            raise ValueError("column beyond line content")
        prefix = content[:index].encode("utf-8")
        byte_offset = self.starts[raw_line] + len(prefix)
        line_utf16_units = len(content.encode("utf-16-le")) // 2
        line_utf8_bytes = len(content.encode("utf-8"))
        return {
            "byte_offset": byte_offset,
            "raw_line": raw_line,
            "raw_column_utf16": raw_col,
            "line_utf16_units": line_utf16_units,
            "line_utf8_bytes": line_utf8_bytes,
            "utf16_byte_delta": len(prefix) - raw_col,
        }

    def position_for_offset(self, offset: int) -> tuple[int, int]:
        """Return 1-based line and 1-based UTF-16 column for a byte offset."""
        if offset < 0 or offset > len(self.data):
            raise ValueError("byte offset out of range")
        raw_line = bisect.bisect_right(self.starts, offset) - 1
        if raw_line < 0 or raw_line >= len(self.lines):
            raise ValueError("offset line out of range")
        line_start = self.starts[raw_line]
        column_bytes = offset - line_start
        if column_bytes < 0 or column_bytes > len(self.lines[raw_line]):
            raise ValueError("offset column out of range")
        raw = self.lines[raw_line]
        prefix_bytes = raw[:column_bytes]
        if prefix_bytes:
            prefix = prefix_bytes.decode("utf-8")
        else:
            prefix = ""
        if prefix.endswith("\r") and raw_line < len(self.lines) - 1:
            prefix = prefix[:-1]
        column_utf16 = len(prefix.encode("utf-16-le")) // 2 + 1
        return raw_line + 1, column_utf16


def node_text(node: Any) -> str:
    raw = node.text
    if isinstance(raw, bytes):
        return raw.decode("utf-8", "replace")
    if raw is None:
        return ""
    return str(raw)


def is_clean_subtree(node: Any) -> bool:
    """True only when node and every descendant/ancestor has no parse error."""
    if node is None or node.has_error or node.is_missing:
        return False
    current = node
    while current is not None:
        if current.type == "ERROR" or current.is_missing:
            return False
        current = current.parent
    return True


def node_at_offset(root: Any, offset: int) -> Any:
    node = root
    while True:
        found = None
        for child in node.children:
            if child.start_byte <= offset < child.end_byte:
                found = child
                break
        if found is None:
            return node
        node = found


def region_id_for(source_map: SourceMap, node: Any) -> str:
    start_line, start_col = source_map.position_for_offset(node.start_byte)
    end_line, end_col = source_map.position_for_offset(node.end_byte)
    return f"{node.type}:{start_line}:{start_col}:{end_line}:{end_col}"


def primary_region(node: Any) -> Any:
    current = node
    fallback = None
    while current is not None:
        if current.type in FUNCTION_REGION_TYPES:
            return current
        if fallback is None and current.type in ("statement_block", "program"):
            fallback = current
        current = current.parent
    return fallback


def enclosing_region_ids(source_map: SourceMap, node: Any, include_self: bool) -> list[str]:
    ids: list[str] = []
    seen: set[tuple[int, int, str]] = set()
    current = node if include_self else node.parent
    while current is not None and len(ids) < MAX_CHAIN:
        if current.type in REGION_TYPES:
            key = (current.start_byte, current.end_byte, current.type)
            if key not in seen:
                seen.add(key)
                ids.append(region_id_for(source_map, current))
        current = current.parent
    return ids


def extract_region_facts(source_map: SourceMap, region: Any) -> dict[str, Any]:
    start_line, start_col = source_map.position_for_offset(region.start_byte)
    end_line, end_col = source_map.position_for_offset(region.end_byte)
    region_id = region_id_for(source_map, region)
    enclosing = enclosing_region_ids(source_map, region, include_self=False)
    clean = is_clean_subtree(region)
    named_kinds: Counter[str] = Counter()
    loop_kinds: Counter[str] = Counter()
    allocation_kinds: Counter[str] = Counter()
    builtin_operations: Counter[str] = Counter()
    call_callee_kinds: Counter[str] = Counter()
    dynamic_boundaries: Counter[str] = Counter()
    named_count = 0
    unnamed_count = 0
    total_nodes = 0
    max_depth = 0
    max_loop_nesting = 0
    loop_count = 0
    allocation_count = 0
    nested_function_count = 0
    builtin_total = 0
    call_expression_count = 0
    new_expression_count = 0
    member_expression_count = 0
    subscript_expression_count = 0
    evidence_complete = clean and (region.end_byte - region.start_byte) <= MAX_REGION_BYTES

    if clean:
        stack: list[tuple[Any, int, int, bool]] = [(region, 0, 0, True)]
        while stack:
            node, depth, loop_depth, is_root = stack.pop()
            total_nodes += 1
            if total_nodes > MAX_REGION_NODES:
                evidence_complete = False
                break
            if depth > MAX_REGION_DEPTH:
                evidence_complete = False
                break
            max_depth = max(max_depth, depth)
            if node.is_named:
                named_count += 1
                named_kinds[node.type] += 1
            else:
                unnamed_count += 1

            node_type = node.type
            child_loop_depth = loop_depth
            if node_type in LOOP_KINDS:
                loop_kinds[node_type] += 1
                loop_count += 1
                child_loop_depth = loop_depth + 1
                max_loop_nesting = max(max_loop_nesting, child_loop_depth)

            if not is_root and node_type in ALLOCATION_KINDS:
                allocation_kinds[node_type] += 1
                allocation_count += 1
                if node_type in NESTED_FUNCTION_KINDS:
                    nested_function_count += 1

            if node_type in DYNAMIC_NODE_CATEGORIES:
                dynamic_boundaries[DYNAMIC_NODE_CATEGORIES[node_type]] += 1

            if node_type == "member_expression":
                member_expression_count += 1
            elif node_type == "subscript_expression":
                subscript_expression_count += 1

            if node_type == "identifier" and node_text(node) == "arguments":
                dynamic_boundaries["arguments_reference"] += 1

            if node_type == "method_definition":
                for child in node.children:
                    if child.type in ("get", "set") or node_text(child) in ("get", "set"):
                        dynamic_boundaries["accessor_definition"] += 1
                        break

            if node_type == "call_expression":
                call_expression_count += 1
                function = node.child_by_field_name("function")
                if function is not None:
                    if function.type == "identifier":
                        call_callee_kinds["identifier"] += 1
                        name = node_text(function)
                        if name == "eval":
                            dynamic_boundaries["eval_call"] += 1
                        elif name == "Function":
                            dynamic_boundaries["function_constructor"] += 1
                        elif name == "require":
                            dynamic_boundaries["require_call"] += 1
                            arguments = node.child_by_field_name("arguments")
                            named_args = [] if arguments is None else [
                                item for item in arguments.named_children
                                if item.type not in ("comment", "html_comment")
                            ]
                            if not (
                                len(named_args) == 1
                                and named_args[0].type == "string"
                            ):
                                dynamic_boundaries["nonliteral_require"] += 1
                        elif name == "import":
                            dynamic_boundaries["dynamic_import"] += 1
                        if name in BUILTIN_GLOBAL_CALLS:
                            builtin_operations[name] += 1
                            builtin_total += 1
                    elif function.type == "member_expression":
                        call_callee_kinds["member_expression"] += 1
                        obj = function.child_by_field_name("object")
                        prop = function.child_by_field_name("property")
                        if (
                            obj is not None
                            and obj.type == "identifier"
                            and prop is not None
                            and prop.type == "property_identifier"
                        ):
                            obj_name = node_text(obj)
                            prop_name = node_text(prop)
                            allowed = BUILTIN_MEMBERS.get(obj_name)
                            if allowed is not None and prop_name in allowed:
                                builtin_operations[f"{obj_name}.{prop_name}"] += 1
                                builtin_total += 1
                    elif function.type == "import":
                        call_callee_kinds["import"] += 1
                        dynamic_boundaries["dynamic_import"] += 1
                    else:
                        callee_type = function.type
                        if not callee_type or not all(
                            (ch.islower() or ch in "_0123456789")
                            for ch in callee_type
                        ):
                            callee_type = "other"
                        call_callee_kinds[callee_type] += 1

            if node_type == "new_expression":
                new_expression_count += 1
                constructor = node.child_by_field_name("constructor")
                if constructor is not None and constructor.type == "identifier":
                    name = node_text(constructor)
                    if name == "Function":
                        dynamic_boundaries["function_constructor"] += 1
                    if name in BUILTIN_NEW_CONSTRUCTORS:
                        builtin_operations[f"new:{name}"] += 1
                        builtin_total += 1

            children = node.children
            for child in reversed(children):
                stack.append((child, depth + 1, child_loop_depth, False))

    named_sum = sum(named_kinds.values())
    if named_count != named_sum:
        raise ValueError("named node aggregate mismatch")
    if loop_count != sum(loop_kinds.values()):
        raise ValueError("loop aggregate mismatch")
    if allocation_count != sum(allocation_kinds.values()):
        raise ValueError("allocation aggregate mismatch")
    if builtin_total != sum(builtin_operations.values()):
        raise ValueError("builtin aggregate mismatch")
    dynamic_total = sum(dynamic_boundaries.values())

    return {
        "region_id": region_id,
        "region_kind": region.type,
        "start_line": start_line,
        "start_column": start_col,
        "end_line": end_line,
        "end_column": end_col,
        "utf8_bytes": region.end_byte - region.start_byte,
        "clean": clean,
        "evidence_complete": evidence_complete,
        "enclosing_region_ids": enclosing,
        "named_node_count": named_count,
        "total_node_count": total_nodes,
        "unnamed_node_count": unnamed_count,
        "node_kinds": dict(sorted(named_kinds.items())),
        "loop_count": loop_count,
        "loop_kinds": dict(sorted(loop_kinds.items())),
        "max_loop_nesting": max_loop_nesting,
        "allocation_count": allocation_count,
        "allocation_kinds": dict(sorted(allocation_kinds.items())),
        "nested_function_count": nested_function_count,
        "builtin_operations": dict(sorted(builtin_operations.items())),
        "builtin_operation_total": builtin_total,
        "call_expression_count": call_expression_count,
        "call_callee_kinds": dict(sorted(call_callee_kinds.items())),
        "new_expression_count": new_expression_count,
        "member_expression_count": member_expression_count,
        "subscript_expression_count": subscript_expression_count,
        "dynamic_boundaries": dict(sorted(dynamic_boundaries.items())),
        "dynamic_boundary_total": dynamic_total,
        "dynamic_boundary_flags": sorted(
            key for key, count in dynamic_boundaries.items() if count > 0
        ),
    }


def count_parse_nodes(root: Any) -> dict[str, Any]:
    nodes_total = 0
    named_total = 0
    error_nodes = 0
    missing_nodes = 0
    stack = [root]
    while stack:
        node = stack.pop()
        nodes_total += 1
        if node.is_named:
            named_total += 1
        if node.type == "ERROR":
            error_nodes += 1
        if node.is_missing:
            missing_nodes += 1
        stack.extend(node.children)
    return {
        "nodes_total": nodes_total,
        "named_nodes_total": named_total,
        "error_nodes": error_nodes,
        "missing_nodes": missing_nodes,
    }


def load_profiling_positions(report: dict[str, Any]) -> tuple[dict[tuple[int, int], dict[str, Any]], dict[str, dict[str, Any]]]:
    if report.get("schema") != PROFILING_SCHEMA:
        raise ValueError("unexpected profiling report schema")
    pins = report.get("pins")
    if not isinstance(pins, dict):
        raise ValueError("profiling report pins missing")
    if pins.get("app_sha256") != PINNED_APP_SHA256:
        raise ValueError("profiling report app pin does not match reviewed payload")
    if report.get("no_timing_claims") is not True:
        raise ValueError("profiling report must be a no-timing-claims report")
    arms_report = report.get("arms")
    if not isinstance(arms_report, dict):
        raise ValueError("profiling report arms missing")

    positions: dict[tuple[int, int], dict[str, Any]] = {}
    arm_info: dict[str, dict[str, Any]] = {}
    for arm in ARMS:
        arm_obj = arms_report.get(arm)
        if not isinstance(arm_obj, dict):
            raise ValueError(f"missing arm {arm}")
        cpu = arm_obj.get("cpu_profile")
        if not isinstance(cpu, dict):
            raise ValueError(f"missing cpu profile for {arm}")
        entries = cpu.get("app_source_positions")
        if not isinstance(entries, list) or not entries:
            raise ValueError(f"missing app source positions for {arm}")
        categories = cpu.get("categories") or {}
        app_category = categories.get("app_js") or {}
        app_samples = app_category.get("samples")
        if not isinstance(app_samples, int) or isinstance(app_samples, bool) or app_samples <= 0:
            raise ValueError(f"invalid app_js sample count for {arm}")
        segments_closed = cpu.get("segments_closed")
        if not isinstance(segments_closed, int) or isinstance(segments_closed, bool) or segments_closed <= 0:
            raise ValueError(f"invalid segments_closed for {arm}")
        arm_info[arm] = {
            "app_js_samples": app_samples,
            "segments_closed": segments_closed,
        }
        for entry in entries:
            if not isinstance(entry, dict):
                raise ValueError("position entry must be an object")
            if entry.get("script_label") != "app_bundle":
                raise ValueError("unexpected script label in CPU profile positions")
            line = entry.get("line")
            column = entry.get("column")
            samples = entry.get("samples")
            segments = entry.get("segments_present", 0)
            repeated = entry.get("repeated_across_segments", False)
            if not all(
                isinstance(value, int) and not isinstance(value, bool)
                for value in (line, column, samples, segments)
            ):
                raise ValueError("position numbers must be integers")
            if line < 1 or column < 1 or samples < 0 or segments < 0:
                raise ValueError("position numbers out of range")
            if not isinstance(repeated, bool):
                raise ValueError("repeated_across_segments must be boolean")
            key = (line, column)
            record = positions.setdefault(
                key,
                {
                    "arm_samples": {arm: 0 for arm in ARMS},
                    "arm_segments_present": {arm: 0 for arm in ARMS},
                    "arm_repeated": {arm: False for arm in ARMS},
                },
            )
            record["arm_samples"][arm] = samples
            record["arm_segments_present"][arm] = segments
            record["arm_repeated"][arm] = repeated
    return positions, arm_info


def build_facts(
    report_path: Path,
    app_path: Path,
) -> dict[str, Any]:
    report_bytes = report_path.read_bytes()
    report = json.loads(report_bytes.decode("utf-8"))
    report_sha = sha256_bytes(report_bytes)
    raw_positions, arm_info = load_profiling_positions(report)

    app_bytes = app_path.read_bytes()
    app_sha = sha256_bytes(app_bytes)
    if app_sha != PINNED_APP_SHA256 or len(app_bytes) != PINNED_APP_BYTES:
        raise ValueError("pinned app payload SHA-256 or size mismatch")
    source_map = SourceMap(app_bytes)

    tree = oz_parse(app_bytes, "source.js")
    root = tree.root_node
    if root is None:
        raise ValueError("Ozagia js_bindings.parse returned no root")
    full_counts = count_parse_nodes(root)

    region_cache: dict[str, dict[str, Any]] = {}
    position_facts: list[dict[str, Any]] = []
    for (line, column), samples in sorted(raw_positions.items()):
        resolved = source_map.resolve_report_position(line, column)
        offset = resolved["byte_offset"]
        node = node_at_offset(root, offset)
        primary = primary_region(node)
        if primary is None:
            raise ValueError("no enclosing region found for position")
        primary_id = region_id_for(source_map, primary)
        if primary_id not in region_cache:
            region_cache[primary_id] = extract_region_facts(source_map, primary)
        chain = enclosing_region_ids(source_map, node, include_self=True)
        if primary_id not in chain:
            chain.insert(0, primary_id)
        node_start_line, node_start_col = source_map.position_for_offset(node.start_byte)
        raw_kind = node.type if node.is_named else "unnamed_token"
        if not raw_kind or not all(
            ch.islower() or ch in "_0123456789" for ch in raw_kind
        ):
            raw_kind = "other_named" if node.is_named else "unnamed_token"
        named_node = node
        while named_node is not None and not named_node.is_named:
            named_node = named_node.parent
        named_kind = named_node.type if named_node is not None else "program"
        if not named_kind or not all(
            ch.islower() or ch in "_0123456789" for ch in named_kind
        ):
            named_kind = "other_named"
        position_facts.append({
            "line": line,
            "column": column,
            "byte_offset": offset,
            "line_utf16_units": resolved["line_utf16_units"],
            "line_utf8_bytes": resolved["line_utf8_bytes"],
            "utf16_byte_delta": resolved["utf16_byte_delta"],
            "node_kind": raw_kind,
            "node_named": bool(node.is_named),
            "named_node_kind": named_kind,
            "node_start_line": node_start_line,
            "node_start_column": node_start_col,
            "on_node_start": node.start_byte == offset,
            "primary_region_id": primary_id,
            "enclosing_region_ids": chain,
            "clean": is_clean_subtree(node),
            "arm_samples": samples["arm_samples"],
            "arm_segments_present": samples["arm_segments_present"],
            "arm_repeated": samples["arm_repeated"],
        })

    facts = {
        "schema": FACTS_SCHEMA,
        "report": {
            "schema": report["schema"],
            "sha256": report_sha,
        },
        "source": {
            "label": "app_bundle",
            "sha256": app_sha,
            "bytes": len(app_bytes),
            "lines": len(source_map.lines),
        },
        "parser": {
            "api": "ozagia.index.js_bindings.parse",
            "suffix": ".js",
            "root_has_error": bool(root.has_error),
            "error_nodes": full_counts["error_nodes"],
            "missing_nodes": full_counts["missing_nodes"],
            "nodes_total": full_counts["nodes_total"],
            "named_nodes_total": full_counts["named_nodes_total"],
        },
        "mapping": {
            "cdp_line_base": 0,
            "report_line_is_cdp_plus_one": True,
            "column_encoding": "utf-16",
            "utf16_byte_correction": True,
            "positions_resolved": len(position_facts),
            "regions_resolved": len(region_cache),
        },
        "arms": arm_info,
        "pattern_gate": {
            "exact_existing_graph_patterns_supplied": False,
            "catalog_status": "unavailable",
            "catalog_verifier": "none",
            "exhaustive_search_performed": False,
            "matched_pattern_ids": [],
            "basis": "no exact existing graph pattern catalog or Rust verifier is available. No exhaustive pattern search was performed.",
        },
        "positions": position_facts,
        "regions": [region_cache[key] for key in sorted(region_cache)],
    }
    assert_sanitized(facts)
    return facts


def run_builder(facts: dict[str, Any], builder: Path) -> dict[str, Any]:
    if not builder.is_file():
        raise SystemExit(f"Rust hotspot aggregator not found: {builder}")
    payload = json.dumps(facts, sort_keys=True, separators=(",", ":"))
    completed = subprocess.run(
        [str(builder)],
        input=payload,
        text=True,
        capture_output=True,
        check=False,
    )
    if completed.returncode != 0:
        raise SystemExit(
            f"Rust hotspot aggregator failed ({completed.returncode}): {completed.stderr.strip()}"
        )
    report = json.loads(completed.stdout)
    if report.get("schema") != REPORT_SCHEMA:
        raise SystemExit("Rust hotspot aggregator returned unexpected schema")
    assert_sanitized(report, "report")
    return report


def write_report(report: dict[str, Any], output: Path) -> None:
    output.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(report, indent=2, sort_keys=True) + "\n"
    temp = output.with_name(output.name + ".tmp")
    temp.write_text(text, encoding="utf-8")
    temp.replace(output)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, default=DEFAULT_REPORT)
    parser.add_argument("--app", type=Path, default=DEFAULT_APP)
    parser.add_argument("--builder", type=Path, default=DEFAULT_BUILDER)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--facts-output", type=Path, default=None)
    args = parser.parse_args(argv)
    facts = build_facts(args.report, args.app)
    if args.facts_output is not None:
        args.facts_output.parent.mkdir(parents=True, exist_ok=True)
        args.facts_output.write_text(
            json.dumps(facts, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )
    report = run_builder(facts, args.builder)
    write_report(report, args.output)
    decision = report["decision"]
    print(
        "wrote sanitized hotspot report: "
        f"positions={report['aggregates']['unique_positions']} "
        f"regions={report['aggregates']['unique_regions']} "
        f"dominant={decision['dominant_position']['line']}:"
        f"{decision['dominant_position']['column']} "
        f"decision={decision['decision']}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
