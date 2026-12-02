# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Safe adapter from installed community Widget IR to editable ScreenLayout.

The alpha adapter supports semantic built-in widgets only. It does not execute
pack JavaScript or interpret arbitrary drawing instructions.
"""

from __future__ import annotations

import hashlib
import json
import re
from pathlib import Path, PurePosixPath
from typing import Any

from display_ir import DisplayIrError, to_definition_json, validate_ir

TARGET_CANVAS_SIZE = 480
MAX_WIDGET_IR_BYTES = 1_048_576
MAX_REFERENCED_ASSET_BYTES = 64 * 1_048_576
MAX_WIDGETS_PER_PACK = 64
PACK_ID_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,127}$")
_HEX_COLOR_RE = re.compile(r"^#(?:[0-9a-f]{3,4}|[0-9a-f]{6}|[0-9a-f]{8})$", re.IGNORECASE)
_FUNCTION_COLOR_RE = re.compile(r"^(?:rgb|rgba|hsl|hsla)\(\s*[0-9.,%/\s+-]+\)$", re.IGNORECASE)
_SAFE_NAMED_COLORS = frozenset(
    {
        "aqua", "black", "blue", "cyan", "fuchsia", "gray", "green",
        "grey", "lime", "magenta", "maroon", "navy", "olive", "orange",
        "purple", "red", "silver", "teal", "transparent", "white", "yellow",
    }
)
_STYLE_COLOR_FIELDS = {
    "accent": "color",
    "color.accent": "color",
    "bar.fill": "color",
    "gauge.fill": "color",
    "warn": "warn_color",
    "color.warn": "warn_color",
    "gauge.warn": "warn_color",
    "crit": "crit_color",
    "color.crit": "crit_color",
    "gauge.crit": "crit_color",
}

# These kinds have a built-in path through the ScreenLayout/browser renderer.
# `custom` is intentionally excluded until a pack renderer can be sandboxed.
SUPPORTED_SEMANTIC_KINDS = frozenset(
    {
        "number",
        "text",
        "gauge",
        "bar",
        "sparkline",
        "status",
        "icon",
        "sankey",
        "treemap",
        "radial_treemap",
        "sunburst",
        "donut",
        "pie",
        "heatmap",
        "radar",
        "area",
        "scatter",
        "topology",
        "waterfall",
        "candlestick",
    }
)


class CommunityWidgetRuntimeError(ValueError):
    """A community widget cannot be converted to the current alpha runtime."""


def definitions_from_installed_pack(
    packs_dir: str | Path,
    pack_id: str,
    *,
    target_width: int = TARGET_CANVAS_SIZE,
    target_height: int = TARGET_CANVAS_SIZE,
) -> list[dict[str, Any]]:
    """Return editable DisplayDefinitions for safe semantic widgets in a pack.

    Layout coordinates and dimensions in community Widget IR are normalized
    fractions of the requested target canvas. The output is ordinary
    ScreenLayout data that the existing editor and renderer can edit/render.
    """
    if not PACK_ID_RE.fullmatch(pack_id or ""):
        raise CommunityWidgetRuntimeError("invalid community pack id")
    target_width = _target_dimension(target_width, "target_width")
    target_height = _target_dimension(target_height, "target_height")

    try:
        root = Path(packs_dir).expanduser().resolve(strict=True)
        pack_dir = root / pack_id
        if pack_dir.is_symlink() or not pack_dir.is_dir():
            raise CommunityWidgetRuntimeError("installed community pack was not found")
        pack_dir = pack_dir.resolve(strict=True)
        pack_dir.relative_to(root)
        manifest_path = pack_dir / "manifest.json"
        if manifest_path.is_symlink() or not manifest_path.is_file():
            raise CommunityWidgetRuntimeError("pack manifest is unavailable")
        manifest_bytes = manifest_path.read_bytes()
        if len(manifest_bytes) > MAX_WIDGET_IR_BYTES:
            raise CommunityWidgetRuntimeError("pack manifest exceeds the size limit")
        manifest = json.loads(manifest_bytes.decode("utf-8"))
    except CommunityWidgetRuntimeError:
        raise
    except (OSError, UnicodeDecodeError, ValueError) as exc:
        raise CommunityWidgetRuntimeError("installed community pack is invalid") from exc

    if not isinstance(manifest, dict) or manifest.get("id") != pack_id:
        raise CommunityWidgetRuntimeError("pack manifest ID does not match its directory")
    if manifest.get("type") != "widget_pack":
        raise CommunityWidgetRuntimeError("community pack is not a widget pack")

    declared_assets: dict[str, dict[str, Any]] = {}
    raw_assets = manifest.get("assets")
    if not isinstance(raw_assets, list):
        raise CommunityWidgetRuntimeError("pack manifest assets must be a list")
    for asset in raw_assets:
        if not isinstance(asset, dict):
            raise CommunityWidgetRuntimeError("pack manifest contains an invalid asset")
        path = asset.get("path")
        if isinstance(path, str):
            declared_assets[path] = asset
        if asset.get("executable") is True or asset.get("kind") == "script":
            raise CommunityWidgetRuntimeError(
                "alpha semantic widgets cannot contain executable pack assets"
            )

    raw_widget_ids = manifest.get("widget_ids")
    if not isinstance(raw_widget_ids, list) or any(
        not isinstance(widget_id, str) or not widget_id.strip()
        for widget_id in raw_widget_ids
    ):
        raise CommunityWidgetRuntimeError("pack manifest must declare widget_ids")
    widget_ids = set(raw_widget_ids)
    if len(widget_ids) != len(raw_widget_ids):
        raise CommunityWidgetRuntimeError("pack manifest contains duplicate widget_ids")
    if not widget_ids:
        return []

    widget_dir = pack_dir / "widgets"
    if widget_dir.is_symlink() or not widget_dir.is_dir():
        raise CommunityWidgetRuntimeError("pack has no widgets directory")
    candidates = sorted(widget_dir.glob("*.json"), key=lambda path: path.name)
    if len(candidates) > MAX_WIDGETS_PER_PACK:
        raise CommunityWidgetRuntimeError("pack has too many Widget IR documents")

    definitions: list[dict[str, Any]] = []
    seen_ids: set[str] = set()
    for path in candidates:
        relative = path.relative_to(pack_dir).as_posix()
        if path.is_symlink() or relative not in declared_assets:
            raise CommunityWidgetRuntimeError(
                f"widget IR {relative!r} is not a declared regular pack asset"
            )
        raw = _read_declared_asset(pack_dir, relative, declared_assets[relative])
        if len(raw) > MAX_WIDGET_IR_BYTES:
            raise CommunityWidgetRuntimeError(f"widget IR {relative!r} exceeds the size limit")
        try:
            ir = json.loads(raw.decode("utf-8"))
            if not isinstance(ir, dict):
                raise CommunityWidgetRuntimeError(f"widget IR {relative!r} must be an object")
            validate_ir(ir)
        except CommunityWidgetRuntimeError:
            raise
        except (UnicodeDecodeError, ValueError, DisplayIrError) as exc:
            raise CommunityWidgetRuntimeError(f"widget IR {relative!r} failed validation") from exc

        widget_id = ir.get("id")
        kind = ir.get("kind")
        if widget_id not in widget_ids:
            raise CommunityWidgetRuntimeError(
                f"widget IR ID {widget_id!r} is not declared by the pack manifest"
            )
        if widget_id in seen_ids:
            raise CommunityWidgetRuntimeError(f"duplicate widget IR ID {widget_id!r}")
        if kind not in SUPPORTED_SEMANTIC_KINDS:
            raise CommunityWidgetRuntimeError(
                f"widget kind {kind!r} is not supported by the semantic alpha renderer"
            )
        seen_ids.add(widget_id)

        _verify_ir_references(pack_dir, ir, declared_assets)
        try:
            definition = _to_editable_definition(
                pack_id,
                manifest,
                ir,
                target_width=target_width,
                target_height=target_height,
            )
        except DisplayIrError as exc:
            raise CommunityWidgetRuntimeError(
                f"widget IR {relative!r} could not be translated"
            ) from exc
        definitions.append(definition)

    if seen_ids != widget_ids:
        missing = sorted(widget_ids - seen_ids)
        raise CommunityWidgetRuntimeError(
            f"pack declares Widget IR IDs without documents: {', '.join(missing)}"
        )
    return definitions


def _read_declared_asset(
    pack_dir: Path,
    relative: str,
    declaration: dict[str, Any],
) -> bytes:
    path = _safe_asset_path(pack_dir, relative)
    try:
        if path.stat().st_size > MAX_REFERENCED_ASSET_BYTES:
            raise CommunityWidgetRuntimeError(
                f"declared asset {relative!r} exceeds the size limit"
            )
        data = path.read_bytes()
    except CommunityWidgetRuntimeError:
        raise
    except OSError as exc:
        raise CommunityWidgetRuntimeError(f"declared asset {relative!r} is unavailable") from exc
    expected_hash = declaration.get("sha256")
    expected_size = declaration.get("size")
    if not isinstance(expected_hash, str) or hashlib.sha256(data).hexdigest() != expected_hash.lower():
        raise CommunityWidgetRuntimeError(f"declared asset {relative!r} failed SHA-256 verification")
    if expected_size is not None and expected_size != len(data):
        raise CommunityWidgetRuntimeError(f"declared asset {relative!r} has the wrong size")
    return data


def _safe_asset_path(pack_dir: Path, relative: str) -> Path:
    if "\\" in relative:
        raise CommunityWidgetRuntimeError("asset paths must use POSIX separators")
    parts = PurePosixPath(relative)
    if parts.is_absolute() or not parts.parts or any(part in {".", ".."} for part in parts.parts):
        raise CommunityWidgetRuntimeError("asset path is not pack-relative")
    candidate = pack_dir.joinpath(*parts.parts)
    cursor = pack_dir
    for part in parts.parts:
        cursor = cursor / part
        if cursor.is_symlink():
            raise CommunityWidgetRuntimeError("pack assets cannot be symlinks")
    try:
        resolved = candidate.resolve(strict=True)
        resolved.relative_to(pack_dir)
    except (OSError, ValueError) as exc:
        raise CommunityWidgetRuntimeError("asset path escaped the installed pack") from exc
    if not resolved.is_file():
        raise CommunityWidgetRuntimeError("pack asset is not a regular file")
    return resolved


def _verify_ir_references(
    pack_dir: Path,
    ir: dict[str, Any],
    declared_assets: dict[str, dict[str, Any]],
) -> None:
    references: list[dict[str, Any]] = []
    assets = ir.get("assets") or []
    if isinstance(assets, list):
        references.extend(asset for asset in assets if isinstance(asset, dict))
    source = ir.get("source")
    original = source.get("original") if isinstance(source, dict) else None
    if isinstance(original, dict):
        references.append(original)

    checked: set[str] = set()
    for reference in references:
        relative = reference.get("path")
        if not isinstance(relative, str) or relative in checked:
            continue
        declaration = declared_assets.get(relative)
        if declaration is None:
            raise CommunityWidgetRuntimeError(
                f"Widget IR references undeclared pack asset {relative!r}"
            )
        reference_hash = reference.get("sha256")
        declared_hash = declaration.get("sha256")
        if not isinstance(reference_hash, str) or not isinstance(declared_hash, str):
            raise CommunityWidgetRuntimeError(
                f"Widget IR asset {relative!r} is missing its hash"
            )
        if reference_hash.lower() != declared_hash.lower():
            raise CommunityWidgetRuntimeError(
                f"Widget IR asset hash for {relative!r} differs from the pack manifest"
            )
        reference_size = reference.get("size")
        if reference_size is not None and reference_size != declaration.get("size"):
            raise CommunityWidgetRuntimeError(
                f"Widget IR asset size for {relative!r} differs from the pack manifest"
            )
        _read_declared_asset(pack_dir, relative, declaration)
        checked.add(relative)


def _to_editable_definition(
    pack_id: str,
    manifest: dict[str, Any],
    ir: dict[str, Any],
    *,
    target_width: int,
    target_height: int,
) -> dict[str, Any]:
    hint = ir.get("layout") if isinstance(ir.get("layout"), dict) else {}
    x = _fraction(hint.get("x", 0.0), "layout.x")
    y = _fraction(hint.get("y", 0.0), "layout.y")
    width_value = hint.get("width")
    height_value = hint.get("height")
    aspect = hint.get("aspect_ratio")
    if width_value is None and height_value is None:
        width = 0.5
        height = width / float(aspect) if aspect else 0.5
    elif width_value is None:
        height = _fraction(height_value, "layout.height")
        width = height * float(aspect) if aspect else height
    elif height_value is None:
        width = _fraction(width_value, "layout.width")
        height = width / float(aspect) if aspect else width
    else:
        width = _fraction(width_value, "layout.width")
        height = _fraction(height_value, "layout.height")
    width = _fraction(width, "layout.width")
    height = _fraction(height, "layout.height")
    if x + width > 1.0 or y + height > 1.0:
        raise CommunityWidgetRuntimeError("normalized widget geometry exceeds the target canvas")

    definition_id = f"community-{pack_id}-{ir['id']}"
    definition = to_definition_json(ir, definition_id=definition_id, version=1)
    layout = definition["layout"]
    layout["id"] = definition_id
    layout["name"] = str(manifest.get("name") or ir.get("label") or definition_id)
    layout["width"] = target_width
    layout["height"] = target_height
    widget = layout["widgets"][0]
    widget["x"] = round(x * target_width)
    widget["y"] = round(y * target_height)
    widget["w"] = max(1, round(width * target_width))
    widget["h"] = max(1, round(height * target_height))
    widget["community_pack_id"] = pack_id
    widget["community_widget_id"] = ir["id"]
    _apply_style_color_tokens(widget, ir.get("style"))
    return definition


def _apply_style_color_tokens(widget: dict[str, Any], style_value: Any) -> None:
    """Project a few literal semantic colors onto existing ScreenLayout fields.

    Theme references and arbitrary style properties are intentionally ignored;
    the complete IR remains in the installed pack for future renderers.
    """
    if not isinstance(style_value, dict):
        return
    tokens = style_value.get("tokens")
    if not isinstance(tokens, dict):
        return
    for token_name, field_name in _STYLE_COLOR_FIELDS.items():
        if token_name not in tokens:
            continue
        color = _safe_color_literal(tokens[token_name])
        if color is not None:
            widget[field_name] = color


def _safe_color_literal(value: Any) -> str | None:
    if isinstance(value, dict):
        if value.get("$type") != "color":
            return None
        value = value.get("$value")
    if not isinstance(value, str):
        return None
    color = value.strip()
    if len(color) > 64:
        return None
    if _HEX_COLOR_RE.fullmatch(color) or _FUNCTION_COLOR_RE.fullmatch(color):
        return color
    if color.lower() in _SAFE_NAMED_COLORS:
        return color.lower()
    return None


def _fraction(value: Any, field: str) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise CommunityWidgetRuntimeError(f"{field} must be a normalized number")
    number = float(value)
    if not 0.0 < number <= 1.0 and field not in {"layout.x", "layout.y"}:
        raise CommunityWidgetRuntimeError(f"{field} must be greater than 0 and at most 1")
    if field in {"layout.x", "layout.y"} and not 0.0 <= number <= 1.0:
        raise CommunityWidgetRuntimeError(f"{field} must be between 0 and 1")
    return number


def _target_dimension(value: Any, field: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or not 1 <= value <= 16_384:
        raise CommunityWidgetRuntimeError(f"{field} must be an integer from 1 to 16384")
    return value


__all__ = ["CommunityWidgetRuntimeError", "definitions_from_installed_pack"]
