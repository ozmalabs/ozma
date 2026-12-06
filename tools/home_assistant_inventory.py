#!/usr/bin/env python3
"""Regenerate the pinned Home Assistant source inventory; no coverage is inferred."""

import argparse
import json
import os
import re
import urllib.request
from pathlib import Path

BASELINES = {
    "core": ("core", "2026.12.0", "7574142344f54a1d052918c7ecb7c5172f2a7dcb"),
    "frontend": ("frontend", "20261125.4", "088640642c8c27ea762641867c4ce07c1d01d5bd"),
    "supervisor": ("supervisor", "2026.12.0", "8ee64eb99ba042c58a0321e11d3af9f88bce7599"),
    "apps": ("addons", "master", "17dc150c7e0cffd771dc5cbfbd0ea12c86fcaec2"),
    "catalogue": ("home-assistant.io", "current", "22d104e0c846e0e526a10b1b23dfac4606435f4e"),
    "android": ("android", "2026.11.1", "743db58e8749709c187d33b2192be9fcc149997b"),
    "ios": ("iOS", "release/2026.12.0/2026.3418", "fb2ed4d2c8fe3d58e346506896366354bee16c98"),
}
SURFACES = {
    "core": {
        "component_manifests": r"homeassistant/components/([^/]+)/manifest\.json",
        "action_definition_files": r"homeassistant/components/([^/]+)/services\.yaml",
        "config_flow_sources": r"homeassistant/components/([^/]+)/config_flow\.py",
        "builtin_blueprints": r"homeassistant/components/([^/]+/blueprints/[^\s]+\.yaml)",
    },
    "frontend": {
        "lovelace_card_sources": r"src/panels/lovelace/cards/(hui-[^/]+-card\.ts|[^/]+/hui-[^/]+-card\.ts)",
        "lovelace_view_sources": r"src/panels/lovelace/views/(hui-[^/]+-view\.ts)",
        "lovelace_strategy_sources": r"src/panels/lovelace/strategies/(.+\.ts)",
    },
    "supervisor": {"api_modules": r"supervisor/api/((?!__init__|const)[^/]+)\.py"},
    "apps": {"official_app_configs": r"([^/]+)/config\.ya?ml"},
    "catalogue": {
        "integration_pages": r"source/_integrations/(.+)\.markdown",
        "dashboard_pages": r"source/_dashboards/(.+)\.markdown",
        "automation_pages": r"source/_docs/(automation/[^\s]+)\.markdown",
    },
    "android": {
        "application_manifests": r"([^/]+/src/(?:main|full)/AndroidManifest\.xml)",
    },
    "ios": {
        "target_manifests": r"(Sources/.+/Info\.plist)",
        "entitlement_files": r"(Configuration/Entitlements/[^/]+\.entitlements)",
    },
}
OUTPUT = Path(__file__).resolve().parents[1] / "docs/home-assistant-source-inventory.json"


def source_tree(repository, commit):
    headers = {"User-Agent": "ozma-home-assistant-inventory"}
    token = os.environ.get("GH_TOKEN")
    if token:
        headers["Authorization"] = f"Bearer {token}"
    request = urllib.request.Request(
        f"https://api.github.com/repos/home-assistant/{repository}/git/trees/{commit}?recursive=1",
        headers=headers,
    )
    with urllib.request.urlopen(request, timeout=60) as response:
        result = json.load(response)
    if result.get("truncated") is not False or result.get("sha") != commit:
        raise RuntimeError(f"Incomplete or unexpected tree for {repository}@{commit}")
    return [entry["path"] for entry in result["tree"] if entry["type"] == "blob"]


def build_inventory():
    inventory = {
        "format": 1,
        "coverage": "Source inventory only; no item is marked qualified by this file.",
        "sources": {},
    }
    for key, (repository, ref, commit) in BASELINES.items():
        paths = source_tree(repository, commit)
        surfaces = {}
        for surface, pattern in SURFACES[key].items():
            expression = re.compile(pattern)
            entries = sorted({match[1] for path in paths if (match := expression.fullmatch(path))})
            if not entries:
                raise RuntimeError(f"No entries for {repository}/{surface}; check the upstream layout")
            surfaces[surface] = entries
        inventory["sources"][key] = {
            "repository": f"home-assistant/{repository}", "ref": ref, "commit": commit,
            "surfaces": surfaces,
        }
    core = set(inventory["sources"]["core"]["surfaces"]["component_manifests"])
    docs = set(inventory["sources"]["catalogue"]["surfaces"]["integration_pages"])
    inventory["catalogue_reconciliation"] = {
        "method": "Literal component-domain/page-slug comparison; aliases and internal roles need review.",
        "source_without_same_named_page": sorted(core - docs),
        "page_without_same_named_component": sorted(docs - core),
    }
    return inventory


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Compare with the tracked snapshot")
    args = parser.parse_args()
    inventory = build_inventory()
    encoded = json.dumps(inventory, indent=2, ensure_ascii=False) + "\n"
    if args.check:
        if OUTPUT.read_text() != encoded:
            parser.exit(1, "Pinned Home Assistant inventory differs from the tracked snapshot\n")
    else:
        OUTPUT.write_text(encoded)
    for key, source in inventory["sources"].items():
        print(key + ": " + ", ".join(f"{name}={len(items)}" for name, items in source["surfaces"].items()))


if __name__ == "__main__":
    main()
