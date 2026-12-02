# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""AutoHotkey & macro-recorder parity: window-conditional hotkeys, hotstrings, and .ahk import."""

from __future__ import annotations

import re
from dataclasses import dataclass, field
from typing import Any, Mapping


class MacroRuleError(ValueError):
    """Raised when an AutoHotkey script or macro rule is invalid."""


@dataclass
class ConditionalHotkey:
    """A hotkey bound with optional `#HotIf` window-title/app conditions."""

    hotkey: str
    action: str
    app_id: str | None = None
    title_contains: str | None = None
    enabled: bool = True

    def matches(self, *, app_id: str = "", title: str = "") -> bool:
        if not self.enabled:
            return False
        if self.app_id and self.app_id.strip().lower() != app_id.strip().lower():
            return False
        if self.title_contains and self.title_contains.strip().lower() not in title.lower():
            return False
        return True


@dataclass
class HotstringRule:
    """Text-expansion hotstring (`::trigger::replacement`)."""

    trigger: str
    replacement: str
    case_sensitive: bool = False
    immediate: bool = False


@dataclass
class AhkImportResult:
    """Parsed AutoHotkey script rules."""

    hotkeys: list[ConditionalHotkey] = field(default_factory=list)
    hotstrings: list[HotstringRule] = field(default_factory=list)
    warnings: list[str] = field(default_factory=list)


def _normalize_ahk_hotkey(raw_key: str) -> str:
    prefixes = {"^": "Ctrl", "!": "Alt", "+": "Shift", "#": "Win"}
    mods: list[str] = []
    idx = 0
    s = raw_key.strip()
    while idx < len(s) and s[idx] in prefixes:
        mods.append(prefixes[s[idx]])
        idx += 1
    key = s[idx:].strip()
    return "+".join([*mods, key]) if mods and key else s


def parse_ahk_script(script: str) -> AhkImportResult:
    """Parse AutoHotkey v1/v2 hotkeys, `#HotIf` blocks, and `::trigger::replacement` hotstrings."""
    if not isinstance(script, str):
        raise MacroRuleError("script must be a string")

    result = AhkImportResult()
    current_app: str | None = None
    current_title: str | None = None

    for raw_line in script.splitlines():
        line = raw_line.split(";", 1)[0].strip()
        if not line:
            continue

        hotif = re.match(r"^#(?:HotIf|IfWinActive)\s*(.*)$", line, re.IGNORECASE)
        if hotif:
            cond = hotif.group(1).strip()
            if not cond:
                current_app = None
                current_title = None
            else:
                exe_match = re.search(r"ahk_exe\s+([^\s\"']+)", cond, re.IGNORECASE)
                current_app = exe_match.group(1) if exe_match else None
                title_part = re.sub(r"ahk_exe\s+[^\s\"']+", "", cond, flags=re.IGNORECASE).strip().strip('"\'')
                current_title = title_part or None
            continue

        hs = re.match(r"^:([^:]*):([^:]+)::(.*)$", line)
        if hs:
            opts, trigger, replacement = hs.group(1), hs.group(2), hs.group(3)
            result.hotstrings.append(
                HotstringRule(
                    trigger=trigger,
                    replacement=replacement,
                    case_sensitive="C" in opts,
                    immediate="*" in opts,
                )
            )
            continue

        hk = re.match(r"^([^:\s]+)::(.*)$", line)
        if hk:
            hotkey = _normalize_ahk_hotkey(hk.group(1))
            action = hk.group(2).strip() or "custom_block"
            result.hotkeys.append(
                ConditionalHotkey(
                    hotkey=hotkey,
                    action=action,
                    app_id=current_app,
                    title_contains=current_title,
                )
            )

    return result


def expand_hotstring(buffer: str, rules: list[HotstringRule | Mapping[str, Any]]) -> str:
    """Expand any matching hotstring at the end of ``buffer``."""
    for rule in rules:
        if isinstance(rule, Mapping):
            trigger = str(rule.get("trigger") or "")
            replacement = str(rule.get("replacement") or "")
            case_sensitive = bool(rule.get("case_sensitive", False))
        else:
            trigger = rule.trigger
            replacement = rule.replacement
            case_sensitive = rule.case_sensitive
        if not trigger or len(buffer) < len(trigger):
            continue
        tail = buffer[-len(trigger) :]
        matched = (tail == trigger) if case_sensitive else (tail.lower() == trigger.lower())
        if matched:
            return buffer[: -len(trigger)] + replacement
    return buffer
