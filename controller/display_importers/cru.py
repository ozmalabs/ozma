# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Lossless CRU (Custom Resolution Utility) EDID .bin, .inf, and JSON importer."""

from __future__ import annotations

import json
import re
from typing import Any

from .base import (
    BaseImporter,
    ImportError as DisplayImportError,
    ImportResult,
    make_source_capture,
    make_source_document,
    make_widget,
)

FORMAT = "cru"
VERSION = "1.0"
MAX_SOURCE_BYTES = 1 * 1024 * 1024
_EDID_HEADER = b"\x00\xff\xff\xff\xff\xff\xff\x00"


def _parse_inf_edid_bytes(text: str) -> bytes | None:
    match = re.search(r'EDID_OVERRIDE[^,\r\n]*,\s*"0"\s*,\s*0x01\s*,\s*(.+)', text, re.IGNORECASE)
    if not match:
        return None
    hex_tokens = re.findall(r"\b([0-9a-fA-F]{2})\b", match.group(1))
    if len(hex_tokens) < 128:
        return None
    return bytes(int(tok, 16) for tok in hex_tokens[:256])


def _decode_edid_block(edid: bytes) -> dict[str, Any]:
    from workspace_parity import decode_dtd_bytes

    if len(edid) < 128 or edid[:8] != _EDID_HEADER:
        raise DisplayImportError("Invalid EDID header (expected 128+ bytes with 00 FF..FF 00)")

    mfg_raw = (edid[8] << 8) | edid[9]
    vendor = "".join(
        chr(((mfg_raw >> shift) & 0x1F) + 64) for shift in (10, 5, 0)
    )
    product_code = edid[10] | (edid[11] << 8)
    checksum_ok = (sum(edid[:128]) % 256) == 0

    timings: list[dict[str, Any]] = []
    monitor_name = ""
    freesync_range: dict[str, Any] | None = None

    for offset in (54, 72, 90, 108):
        desc = edid[offset : offset + 18]
        pclk = desc[0] | (desc[1] << 8)
        if pclk != 0:
            timings.append(decode_dtd_bytes(desc))
        elif desc[3] == 0xFC:
            monitor_name = desc[5:18].split(b"\n", 1)[0].decode("ascii", errors="ignore").strip()
        elif desc[3] == 0xFD:
            freesync_range = {"min_hz": int(desc[5]), "max_hz": int(desc[6])}

    return {
        "vendor_id": vendor,
        "product_code": product_code,
        "monitor_name": monitor_name or f"{vendor}-{product_code:04X}",
        "checksum_valid": checksum_ok,
        "detailed_timings": timings,
        "freesync_range": freesync_range,
    }


class CruImporter(BaseImporter):
    """Import CRU EDID `.bin`, `.inf` overrides, or CRU JSON profiles."""

    format = FORMAT
    version = VERSION
    aliases = ("cru_edid", "edid_bin", "edid_inf")

    def can_import(self, filename: str, raw: bytes) -> bool:
        lower = filename.lower()
        if raw[:8] == _EDID_HEADER:
            return True
        if lower.endswith(".inf") and b"EDID_OVERRIDE" in raw:
            return True
        if "cru" in lower and lower.endswith(".json"):
            return True
        return False

    def parse(self, name: str, raw: bytes, context: Any = None) -> ImportResult:
        _ = context
        data = bytes(raw)
        if len(data) > MAX_SOURCE_BYTES:
            raise DisplayImportError("CRU payload exceeds 1 MiB")

        lower = name.lower()
        if data[:8] == _EDID_HEADER:
            parsed = _decode_edid_block(data)
            source_kind = "edid_bin"
        elif lower.endswith(".inf") or b"EDID_OVERRIDE" in data:
            edid_bytes = _parse_inf_edid_bytes(data.decode("utf-8", errors="replace"))
            if not edid_bytes:
                raise DisplayImportError("Could not extract 128-byte EDID_OVERRIDE from .inf")
            parsed = _decode_edid_block(edid_bytes)
            source_kind = "edid_inf"
        else:
            try:
                parsed = json.loads(data.decode("utf-8"))
            except Exception as exc:
                raise DisplayImportError(f"Invalid CRU JSON: {exc}") from exc
            if not isinstance(parsed, dict):
                raise DisplayImportError("CRU JSON root must be an object")
            source_kind = "cru_json"

        timings = parsed.get("detailed_timings") or []
        mon_name = str(parsed.get("monitor_name") or "CRU Display")
        widgets: list[dict[str, Any]] = [
            make_widget(
                "cru-display-summary",
                "card",
                self.format,
                json.dumps({"monitor_name": mon_name, "source_kind": source_kind}, sort_keys=True).encode("utf-8"),
                label=mon_name,
                layout={"x": 16, "y": 16, "width": 440, "height": 96},
                extensions={"cru": {"source_kind": source_kind}},
            )
        ]

        y = 128
        for idx, t in enumerate(timings[:8]):
            ha = t.get("h_active", 0)
            va = t.get("v_active", 0)
            hz = t.get("refresh_hz", 60.0)
            widgets.append(
                make_widget(
                    f"cru-timing-{idx}",
                    "text",
                    self.format,
                    json.dumps(t, sort_keys=True).encode("utf-8"),
                    label=f"{ha}x{va} @ {hz}Hz",
                    layout={"x": 16, "y": y, "width": 440, "height": 52},
                    extensions={"cru": {"timing": t}},
                )
            )
            y += 64

        return ImportResult(
            format=self.format,
            version=self.version,
            raw=data,
            widgets=widgets,
            source_document=make_source_document(self.format, self.version, data, parsed=parsed),
            source_capture=make_source_capture(
                self.format,
                self.version,
                data,
                captured=["detailed_timings", "edid_metadata"],
            ),
            assets=[],
            warnings=[],
            extensions={"cru": parsed, "source_kind": source_kind, "executable": False},
        )
