#!/usr/bin/env python3
"""Regenerate and validate the pinned ESPHome source/docs inventory.

Run with --tag TAG to compare an upstream release to the tracked baseline.
Schema, transcript, simulation, and hardware evidence are distinct fields;
source changes invalidate the evidence fingerprint for review.
"""
import argparse
import json
import re
import subprocess
import urllib.request
from pathlib import Path

SOURCE_REPO = "https://api.github.com/repos/esphome/esphome"
DOCS_REPO = "https://api.github.com/repos/esphome/esphome.io"
DEFAULT_TAG = "2026.11.2"
OUT = Path("docs/esphome-compatibility-matrix.json")
DISPOSITIONS = {"Device IR definition", "protocol adapter", "ESPHome bridge",
                "platform/host service", "internal helper", "unsupported"}

# Documentation names that intentionally describe several implementation
# directories or a shared implementation. Keep this explicit and versioned;
# an unknown name remains unresolved rather than receiving a guessed mapping.
DOC_ALIASES = {
    "binary_sensor/ttp229": ["ttp229_bsf", "ttp229_lsf"],
    "display/lcd_display": ["lcd_base", "lcd_gpio", "lcd_pcf8574"],
    **{f"display/{name}": [f"{name}_base", f"{name}_spi"]
       for name in ("sh1122", "ssd1322", "ssd1325", "ssd1331", "ssd1351")},
    **{f"display/{name}": [f"{name}_base", f"{name}_spi", f"{name}_i2c"]
       for name in ("ssd1306", "ssd1327", "st7567")},
    "display_menu": ["display_menu_base", "graphical_display_menu"],
    "light/fastled": ["fastled_base", "fastled_clockless", "fastled_spi"],
    "lvgl/layouts": ["lvgl"], "lvgl/widgets": ["lvgl"],
    "mcp230xx": ["mcp23008", "mcp23016", "mcp23017", "mcp23xxx_base", "mcp23x08_base", "mcp23x17_base"],
    "mcp23Sxx": ["mcp23s08", "mcp23s17", "mcp23xxx_base"],
    "sensor/bme280": ["bme280_base", "bme280_i2c", "bme280_spi"],
    "sensor/dfrobot_sen0465": ["dfrobot_sen0465_base", "dfrobot_sen0465_i2c", "dfrobot_sen0465_uart"],
    "sensor/gl_r01": ["gl_r01_i2c"],
    "sensor/ina2xx": ["ina2xx_base", "ina2xx_i2c", "ina2xx_spi"],
    "sensor/spa06": ["spa06_base", "spa06_i2c", "spa06_spi"],
}
FILTER_DOCS = {f"sensor/filter/{name}" for name in (
    "calibrate_linear", "calibrate_polynomial", "clamp", "debounce", "delta",
    "filter_out", "heartbeat", "lambda", "max", "median", "min", "multiply",
    "offset", "or", "quantile", "rh_correction", "round",
    "round_to_multiple_of", "round_to_significant_digits", "skip_initial",
    "sliding_window_moving_average", "throttle", "throttle_average",
    "throttle_with_priority", "timeout", "to_ntc_resistance", "to_ntc_temperature")}


def get(url):
    req = urllib.request.Request(url, headers={"User-Agent": "ozma-esphome-inventory"})
    with urllib.request.urlopen(req, timeout=60) as response:
        return json.load(response)


def resolve(repo, tag):
    ref = get(f"{repo}/git/ref/tags/{tag}")["object"]
    while ref["type"] == "tag":
        ref = get(ref["url"])["object"]
    return ref["sha"]


def tree(repo, sha):
    result = get(f"{repo}/git/trees/{sha}?recursive=1")
    if result.get("truncated"):
        raise RuntimeError(f"GitHub tree for {repo}@{sha} was truncated")
    return result["tree"]


def raw_text(repo, commit, path):
    url = repo.replace("https://api.github.com/repos/", "https://raw.githubusercontent.com/")
    req = urllib.request.Request(f"{url}/{commit}/{path}", headers={"User-Agent": "ozma-esphome-inventory"})
    with urllib.request.urlopen(req, timeout=60) as response:
        return response.read().decode("utf-8")


def docs_url(rel):
    slug = rel.removesuffix(".mdx").removesuffix(".md").removesuffix("/index")
    return "https://esphome.io/components/" + slug.rstrip("/") + "/"


def docs_slug_path(url):
    slug = url.removeprefix("https://esphome.io/components/").strip("/")
    return f"src/content/docs/components/{slug}/index.mdx" if slug else "src/content/docs/components/index.mdx"


def docs_catalog_inventory(docs_tree, docs_commit):
    """Reconstruct component cards and unique component destinations in sidebar.

    The pinned Astro config creates sidebar entries from root component MDX
    files and one level of child MDX files. The component index contains the
    card catalog; card duplicates are retained as catalog entries.
    """
    prefix = "src/content/docs/components/"
    docs = [e for e in docs_tree if e["type"] == "blob" and e["path"].startswith(prefix)
            and e["path"].endswith((".md", ".mdx"))]
    by_path = {e["path"]: e for e in docs}
    by_url = {}
    for entry in docs:
        rel = entry["path"].removeprefix(prefix)
        by_url.setdefault(docs_url(rel), []).append(entry)

    index_path = "src/content/docs/components/index.mdx"
    config_path = "astro.config.mjs"
    index_tree = next((e for e in docs_tree if e["path"] == index_path and e["type"] == "blob"), None)
    config_tree = next((e for e in docs_tree if e["path"] == config_path and e["type"] == "blob"), None)
    if not index_tree or not config_tree:
        raise RuntimeError("pinned docs tree is missing component index or Astro config")
    index_text = raw_text(DOCS_REPO, docs_commit, index_path)
    config_text = raw_text(DOCS_REPO, docs_commit, config_path)
    if "function getComponentItems()" not in config_text or "src/content/docs/components" not in config_text:
        raise RuntimeError("pinned Astro sidebar implementation changed; update sidebar enumerator")

    card_pattern = re.compile(r"\[\s*(['\"])(.*?)\1\s*,\s*(['\"])(/components/[^'\"]+)\3")
    cards = [{"label": m.group(2), "url": "https://esphome.io" + m.group(4).rstrip("/") + "/"}
             for m in card_pattern.finditer(index_text)]
    sidebar_urls = set()
    for entry in docs:
        rel = entry["path"].removeprefix(prefix)
        parts = rel.split("/")
        if len(parts) == 1:
            if parts[0] != "index.mdx" and parts[0].endswith(".mdx"):
                sidebar_urls.add(docs_url(rel))
        elif len(parts) == 2 and parts[0] != "images" and parts[1].endswith(".mdx"):
            sidebar_urls.add(docs_url(rel))

    card_urls = {card["url"] for card in cards}
    records = []
    for ordinal, card in enumerate(cards):
        records.append({**card, "catalog_kind": "component-card", "catalog_ordinal": ordinal})
    for url in sorted(sidebar_urls - card_urls):
        records.append({"label": None, "url": url, "catalog_kind": "sidebar-only", "catalog_ordinal": None})

    unresolved = sorted({r["url"] for r in records if r["url"] not in by_url})
    if unresolved:
        raise RuntimeError(f"component cards/sidebar links without docs source: {unresolved[:10]}")
    return docs, by_url, records, {
        "docs_index_path": index_path, "docs_index_blob": index_tree["sha"],
        "sidebar_config_path": config_path, "sidebar_config_blob": config_tree["sha"],
        "card_count": len(cards), "card_unique_destinations": len(card_urls),
        "duplicate_card_entries": len(cards) - len(card_urls),
        "sidebar_unique_destinations": len(sidebar_urls),
        "sidebar_only_destinations": len(sidebar_urls - card_urls),
        "entry_count": len(records), "unique_destinations": len({r["url"] for r in records}),
        "previously_reported_entry_count": 926,
        "previously_reported_unique_destinations": 833,
        "previous_report_status": "unverified-no-reproducible-provenance",
    }


def inventory(tag):
    commit = resolve(SOURCE_REPO, tag)
    docs_commit = resolve(DOCS_REPO, tag)
    src_tree = tree(SOURCE_REPO, commit)
    docs_tree = tree(DOCS_REPO, docs_commit)
    modules = {}
    for entry in src_tree:
        parts = entry["path"].split("/")
        if len(parts) > 3 and parts[:2] == ["esphome", "components"]:
            modules.setdefault(parts[2], []).append(entry)
    # The inventory is the component index card list (keeping duplicates) plus
    # destinations that the generated component sidebar contributes uniquely.
    docs, docs_by_url, catalog_entries, docs_reconciliation = docs_catalog_inventory(docs_tree, docs_commit)
    docs_by_module = {}
    for item in docs:
        rel = item["path"].removeprefix("src/content/docs/components/")
        stem = Path(rel).parent.name if Path(rel).name == "index.mdx" else Path(rel).stem
        stem = stem.lower().replace("-", "_")
        docs_by_module.setdefault(stem, []).append(item)
    items = []
    for name in sorted(modules):
        entries = modules[name]
        # Git blob IDs fingerprint the exact implementation snapshot.
        fingerprint = ":".join(sorted(e["sha"] for e in entries if e["type"] == "blob"))
        matching_docs = docs_by_module.get(name, [])
        files = {Path(entry["path"]).name for entry in entries if entry["type"] == "blob"}
        doc_families = {Path(d["path"]).parent.name for d in matching_docs}
        entity_families = doc_families & {"sensor", "binary_sensor", "switch", "number", "button"}
        # These are source-shape conclusions, not proof that every ESPHome
        # option or board works through Ozma. The bridge maps these API entity
        # families only; other components remain firmware-only or unsupported.
        if name in {"api", "core", "component", "helpers", "logger", "network", "preferences"}:
            disposition, owner, limitation = "internal helper", "ESPHome firmware", "Internal firmware infrastructure; not a standalone Ozma peripheral."
        elif entity_families:
            disposition, owner = "ESPHome bridge", "ESPHome Native API bridge"
            limitation = "Read-only bridge coverage is limited to listed entity family and exposed API state; options/targets are not qualified."
        elif any(file.endswith((".py", ".cpp", ".h")) for file in files):
            disposition, owner = "platform/host service", "ESPHome firmware backend"
            limitation = "No matching implemented Ozma bridge entity or native Device IR definition was established by this inventory."
        else:
            disposition, owner = "unsupported", "unassigned"
            limitation = "No implementation files found in pinned source snapshot; review directory classification."
        items.append({
            "id": name, "source": f"esphome/components/{name}",
            "source_url": f"https://github.com/esphome/esphome/tree/{tag}/esphome/components/{name}",
            "source_fingerprint": fingerprint,
            "docs": [{"path": d["path"], "url": "https://esphome.io/components/" +
                      d["path"].removeprefix("src/content/docs/components/").removesuffix(".mdx").removesuffix(".md").removesuffix("/index").rstrip("/") + "/"}
                     for d in matching_docs],
            "docs_aliases": [], "family": sorted(entity_families)[0] if entity_families else "firmware-component",
            "bus": None, "mode": "read-only entity state" if disposition == "ESPHome bridge" else "firmware configuration",
            "target": "not qualified", "adapter_target": "not qualified", "tested_options": [],
            "external_component": {"version": None, "source": None},
            "owner": owner, "disposition": disposition,
            "evidence": {"schema": None, "transcript": None, "simulation": None, "hardware": None,
                         "reviewed_source_fingerprint": None},
            "triage_basis": {"source_files": sorted(files), "docs_paths": [d["path"] for d in matching_docs],
                             "method": "pinned source filename and documentation-domain heuristic; requires human confirmation"},
            "limitations": [limitation],
        })
    page_mappings = []
    for d in docs:
        rel = d["path"].removeprefix("src/content/docs/components/")
        slug = rel.removesuffix(".mdx").removesuffix(".md")
        slug = slug.removesuffix("/index")
        leaf = Path(rel).parent.name if Path(rel).name == "index.mdx" else Path(rel).stem
        key = leaf.lower().replace("-", "_")
        doc_key = slug.rstrip("/")
        if doc_key in DOC_ALIASES:
            mapped_names, mapping = DOC_ALIASES[doc_key], "explicit-alias"
        elif doc_key in FILTER_DOCS:
            mapped_names, mapping = ["sensor"], "shared-implementation"
        elif key in modules:
            mapped_names, mapping = [key], "exact-name"
        elif doc_key in {"", "index"}:
            mapped_names, mapping = [], "catalog-index"
        else:
            mapped_names, mapping = [], "unresolved-alias-or-doc-only"
        mapped = [f"esphome/components/{name}" for name in mapped_names if name in modules]
        if mapping in {"explicit-alias", "shared-implementation"} and len(mapped) != len(mapped_names):
            mapping = "invalid-explicit-alias"
        page_mappings.append({"path": d["path"], "url": docs_url(rel),
                             "implementation_directories": mapped,
                             "mapping": mapping,
                             "mapping_evidence": "explicit alias table" if mapping == "explicit-alias" else
                                 "shared ESPHome sensor filter implementation" if mapping == "shared-implementation" else
                                 "normalized docs leaf matches upstream source directory" if mapping == "exact-name" else
                                 "upstream component index; navigation page, not an implementation" if mapping == "catalog-index" else None})
    by_source = {item["source"]: item for item in items}
    for doc in page_mappings:
        rel = doc["path"].removeprefix("src/content/docs/components/")
        domain = Path(rel).parts[0] if len(Path(rel).parts) > 1 else ""
        for source in doc["implementation_directories"]:
            item = by_source[source]
            link = {"path": doc["path"], "url": doc["url"]}
            if link not in item["docs"]:
                item["docs"].append(link)
            if doc["mapping"] == "explicit-alias":
                item["docs_aliases"].append(doc["path"])
            if domain in {"sensor", "binary_sensor", "switch", "number", "button"}:
                item["family"] = domain
                item["mode"] = "read-only entity state"
                item["owner"] = "ESPHome Native API bridge"
                item["disposition"] = "ESPHome bridge"
                item["limitations"] = ["Read-only bridge coverage is limited to listed entity family and exposed API state; options/targets are not qualified."]
    page_mapping_by_url = {}
    for page in page_mappings:
        page_mapping_by_url.setdefault(page["url"], []).append(page)
    docs_catalog = []
    for entry in catalog_entries:
        url = entry["url"]
        page = page_mapping_by_url[url][0]
        docs_catalog.append({**page, "catalog_kind": entry["catalog_kind"],
                             "catalog_label": entry["label"], "catalog_ordinal": entry["catalog_ordinal"]})
    unique_docs = {entry["url"] for entry in docs_catalog}
    # A directory is in the review queue until a human has reviewed its
    # source fingerprint. Source-shape classification is only a triage hint;
    # it is not an evidence tier. Keep the old 153 figure as an explicitly
    # unverified historical claim instead of manufacturing its missing list.
    review_items = [item["id"] for item in items
                    if item["evidence"].get("reviewed_source_fingerprint") != item["source_fingerprint"]]
    return {"upstream": "esphome/esphome", "tag": tag, "commit": commit,
            "docs_upstream": "esphome/esphome.io", "docs_commit": docs_commit,
            "docs_snapshot_date": "2026-12-03", "source_count": len(items),
            "docs_page_count": len(docs), "docs_catalog_entry_count": len(docs_catalog),
            "docs_count": len(unique_docs), "docs_reconciliation": docs_reconciliation,
            "manual_review_queue": {"count": len(review_items), "status": "derived-from-unreviewed-source-fingerprints",
                                    "items": review_items,
                                    "legacy_reported_count": 153,
                                    "legacy_count_status": "unverified-no-source-list-found",
                                    "blocker": "The historical 153-module queue has no source list in the tracked inputs; this reproducible queue lists every source directory whose exact fingerprint has not been reviewed."},
            "docs_catalog": docs_catalog, "items": items}


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--tag", default=DEFAULT_TAG)
    p.add_argument("--check", action="store_true", help="report additions, removals, source changes, and evidence invalidations")
    p.add_argument("--check-source-checkout", metavar="PATH",
                   help="compare source fingerprints with a local ESPHome Git checkout (offline; docs are not checked)")
    p.add_argument("--validate", action="store_true", help="validate tracked inventory structure and duplicates")
    args = p.parse_args()
    old = json.loads(OUT.read_text()) if OUT.exists() else {"items": []}
    if args.check_source_checkout:
        checkout = str(Path(args.check_source_checkout).resolve())
        commit = subprocess.check_output(["git", "-C", checkout, "rev-parse", "HEAD"], text=True).strip()
        output = subprocess.check_output([
            "git", "-C", checkout, "ls-tree", "-r", "--full-tree",
            "--format=%(objectname) %(path)", "HEAD", "--", "esphome/components",
        ], text=True)
        modules = {}
        for line in output.splitlines():
            blob, path = line.split(" ", 1)
            parts = path.split("/")
            if len(parts) >= 4 and parts[:2] == ["esphome", "components"]:
                modules.setdefault(parts[2], []).append(blob)
        fingerprints = {name: ":".join(sorted(blobs)) for name, blobs in modules.items()}
        before = {i["id"]: i for i in old["items"]}
        after = fingerprints
        added, removed = sorted(after.keys() - before.keys()), sorted(before.keys() - after.keys())
        changed = sorted(k for k in before.keys() & after.keys()
                         if before[k].get("source_fingerprint") != after[k])
        invalidated = [k for k in changed if any(before[k].get("evidence", {}).get(t)
                      for t in ("schema", "transcript", "simulation", "hardware", "reviewed_source_fingerprint"))]
        print(f"local ESPHome source checkout: {commit}; {len(after)} component directories")
        print(f"source added: {added}\nsource removed: {removed}\nsource changed: {changed}")
        print(f"evidence review required: {invalidated}")
        print("documentation catalog was not checked")
        return
    # Validation is offline and read-only; regeneration is an explicit separate
    # operation so a CI check cannot change the reviewed baseline.
    current = (json.loads(OUT.read_text()) if OUT.exists() else {"items": []}) if args.validate else inventory(args.tag)
    if args.validate:
        ids = [i["id"] for i in current["items"]]
        if len(ids) != len(set(ids)) or len(ids) != current["source_count"]:
            raise SystemExit("inventory validation failed: duplicate IDs or count mismatch")
        doc_urls = {d["url"] for d in current["docs_catalog"]}
        if len(current["docs_catalog"]) != current.get("docs_catalog_entry_count") or len(doc_urls) != current["docs_count"]:
            raise SystemExit("inventory validation failed: docs entry/destination count mismatch")
        dr = current.get("docs_reconciliation", {})
        if (dr.get("card_count", -1) + dr.get("sidebar_only_destinations", -1) != dr.get("entry_count") or
                dr.get("card_unique_destinations", -1) + dr.get("sidebar_only_destinations", -1) != dr.get("unique_destinations") or
                dr.get("duplicate_card_entries", -1) != dr.get("card_count", -1) - dr.get("card_unique_destinations", -1) or
                dr.get("entry_count") != current.get("docs_catalog_entry_count") or
                dr.get("unique_destinations") != current.get("docs_count") or
                not dr.get("docs_index_blob") or not dr.get("sidebar_config_blob") or
                dr.get("previously_reported_entry_count") != 926 or
                dr.get("previously_reported_unique_destinations") != 833 or
                dr.get("previous_report_status") != "unverified-no-reproducible-provenance"):
            raise SystemExit("inventory validation failed: docs card/sidebar reconciliation is inconsistent")
        card_ordinals = [d["catalog_ordinal"] for d in current["docs_catalog"]
                         if d.get("catalog_kind") == "component-card"]
        if len(card_ordinals) != len(set(card_ordinals)):
            raise SystemExit("inventory validation failed: duplicate component-card ordinals")
        if any(d.get("catalog_kind") not in {"component-card", "sidebar-only"} for d in current["docs_catalog"]):
            raise SystemExit("inventory validation failed: unknown docs catalog entry kind")
        valid_dirs = {i["source"] for i in current["items"]}
        if any(path not in valid_dirs for doc in current["docs_catalog"]
               for path in doc["implementation_directories"]):
            raise SystemExit("inventory validation failed: docs mapping references unknown source")
        invalid_dispositions = sorted({i.get("disposition") for i in current["items"]} - DISPOSITIONS)
        if invalid_dispositions:
            raise SystemExit(f"inventory validation failed: unknown dispositions {invalid_dispositions}")
        stale_evidence = [i["id"] for i in current["items"]
                          if any(i.get("evidence", {}).get(t) for t in ("schema", "transcript", "simulation", "hardware"))
                          and i.get("evidence", {}).get("reviewed_source_fingerprint") != i["source_fingerprint"]]
        if stale_evidence:
            raise SystemExit(f"inventory validation failed: evidence fingerprint mismatch {stale_evidence[:10]}")
        from collections import Counter
        # Validate the tracked snapshot itself. Do not silently regenerate or
        # overwrite it during a validation-only invocation.
        tracked = json.loads(OUT.read_text()) if OUT.exists() else None
        if tracked is None:
            raise SystemExit("inventory validation failed: tracked matrix does not exist")
        required = {"source", "source_fingerprint", "disposition", "family", "bus", "mode",
                    "target", "adapter_target", "tested_options", "owner", "evidence",
                    "external_component", "limitations"}
        defects = []
        for item in tracked.get("items", []):
            missing = sorted(required - item.keys())
            if missing:
                defects.append(f"{item.get('id', '<unknown>')}: missing {','.join(missing)}")
                continue
            if item["source"] != f"esphome/components/{item['id']}":
                defects.append(f"{item['id']}: source path does not match item ID")
            if not isinstance(item["tested_options"], list):
                defects.append(f"{item['id']}: tested_options must be a list (empty means none qualified)")
            if not item["target"] or not item["adapter_target"]:
                defects.append(f"{item['id']}: target and adapter_target must be explicit; use 'not qualified' when untested")
            evidence = item.get("evidence", {})
            tiers = {"schema", "transcript", "simulation", "hardware", "reviewed_source_fingerprint"}
            if tiers - evidence.keys():
                defects.append(f"{item['id']}: incomplete evidence tiers")
            has_claim = any(evidence.get(t) for t in ("schema", "transcript", "simulation", "hardware"))
            if has_claim and (item["target"] == "not qualified" or item["adapter_target"] == "not qualified" or not item["tested_options"]):
                defects.append(f"{item['id']}: evidence lacks exact target/adapter and tested options")
            if has_claim and evidence.get("reviewed_source_fingerprint") != item["source_fingerprint"]:
                defects.append(f"{item['id']}: evidence fingerprint is stale")
            external = item["external_component"]
            if not isinstance(external, dict) or not {"source", "version"} <= external.keys():
                defects.append(f"{item['id']}: external_component must state source and version or null")
                external = {}
            if external.get("source") and not external.get("version"):
                defects.append(f"{item['id']}: external component source lacks pinned version")
        bad_mapping = [d["path"] for d in tracked.get("docs_catalog", [])
                       if d.get("mapping") in {"invalid-explicit-alias", "unresolved-alias-or-doc-only"}]
        if bad_mapping:
            defects.append("unresolved docs destinations: " + ", ".join(bad_mapping[:8]))
        queue = tracked.get("manual_review_queue", {})
        expected_review = sorted(i["id"] for i in tracked.get("items", [])
                                 if i.get("evidence", {}).get("reviewed_source_fingerprint") != i.get("source_fingerprint"))
        if (queue.get("items") != expected_review or queue.get("count") != len(expected_review)
                or queue.get("status") != "derived-from-unreviewed-source-fingerprints"
                or queue.get("legacy_reported_count") != 153
                or queue.get("legacy_count_status") != "unverified-no-source-list-found"):
            defects.append("manual-review queue must exactly list every source fingerprint lacking human review and retain legacy 153-count provenance status")
        if defects:
            raise SystemExit("inventory validation failed: " + "; ".join(defects[:20]))
        dispositions = Counter(i["disposition"] for i in tracked["items"])
        mapped_urls = {d["url"] for d in tracked["docs_catalog"] if d["implementation_directories"]}
        unresolved = tracked["docs_count"] - len(mapped_urls)
        reconciliation = tracked["docs_reconciliation"]
        print(f"valid tracked matrix: {len(ids)} unique source items; {tracked['docs_catalog_entry_count']} docs catalog entries; {tracked['docs_count']} unique destinations")
        print(f"docs map: cards={reconciliation['card_count']}; card_unique={reconciliation['card_unique_destinations']}; duplicate_card_entries={reconciliation['duplicate_card_entries']}; sidebar_unique={reconciliation['sidebar_unique_destinations']}; sidebar_only={reconciliation['sidebar_only_destinations']}")
        print(f"docs mapping: {len(mapped_urls)} linked; {unresolved} destinations without source")
        print(f"pinned docs snapshot: {reconciliation['entry_count']} catalog entries/{reconciliation['unique_destinations']} destinations reconstructed from recorded source blobs; earlier report {reconciliation['previously_reported_entry_count']}/{reconciliation['previously_reported_unique_destinations']} is unverified (no reproducible provenance)")
        queue = tracked["manual_review_queue"]
        print(f"manual-review queue: {queue['count']} source directories pending exact-fingerprint review; legacy 153 count unverified (no source list found)")
        print("source triage (heuristic pending review): " + ", ".join(f"{k}={v}" for k, v in sorted(dispositions.items())))
        return
    before = {i["id"]: i for i in old["items"]}
    after = {i["id"]: i for i in current["items"]}
    if args.check:
        added, removed = sorted(after.keys()-before.keys()), sorted(before.keys()-after.keys())
        changed = sorted(k for k in before.keys() & after.keys()
                         if before[k].get("source_fingerprint") != after[k].get("source_fingerprint"))
        invalidated = [k for k in changed if any(before[k].get("evidence", {}).get(t)
                      for t in ("schema", "transcript", "simulation", "hardware", "reviewed_source_fingerprint"))]
        old_docs = {(d.get("catalog_kind"), d.get("catalog_ordinal"), d.get("url")): d for d in old.get("docs_catalog", [])}
        new_docs = {(d.get("catalog_kind"), d.get("catalog_ordinal"), d.get("url")): d for d in current["docs_catalog"]}
        docs_added = sorted(new_docs.keys() - old_docs.keys())
        docs_removed = sorted(old_docs.keys() - new_docs.keys())
        docs_changed = sorted(key for key in old_docs.keys() & new_docs.keys()
                              if (old_docs[key].get("mapping"), old_docs[key].get("implementation_directories"), old_docs[key].get("path"), old_docs[key].get("catalog_label")) !=
                                 (new_docs[key].get("mapping"), new_docs[key].get("implementation_directories"), new_docs[key].get("path"), new_docs[key].get("catalog_label")))
        print(f"counts: source={len(after)} docs_catalog_entries={len(new_docs)} docs_unique_destinations={len({d['url'] for d in current['docs_catalog']})}")
        print(f"source added: {added}\nsource removed: {removed}\nsource changed: {changed}")
        print(f"docs added: {docs_added}\ndocs removed: {docs_removed}\ndocs mapping changed: {docs_changed}")
        print(f"evidence review required: {invalidated}")
        return
    # Preserve reviewed fields only when the implementation snapshot matches.
    for item in current["items"]:
        prev = before.get(item["id"])
        if prev and prev.get("source_fingerprint") == item["source_fingerprint"]:
            for key in ("bus", "target", "adapter_target", "tested_options", "external_component", "evidence"):
                if key in prev and prev[key] is not None:
                    item[key] = prev[key]
    OUT.write_text(json.dumps(current, indent=2) + "\n")
    print(f"{args.tag} {current['commit']}: {current['source_count']} source directories; {current['docs_catalog_entry_count']} docs catalog entries; {current['docs_count']} unique destinations")


if __name__ == "__main__":
    main()
