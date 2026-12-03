import json
from pathlib import Path

from controller.network_ir.model import analyze
from controller.network_ir.openwrt import import_openwrt, parse_uci_export, supported_operations

FIXTURE = Path(__file__).parents[1] / "network_ir" / "fixtures" / "openwrt-25.12.6-x86-64-2026-12-03.json"
OBSERVED_AT = "2026-12-03T06:00:00Z"


def fixture():
    return json.loads(FIXTURE.read_text())


def observations():
    data = fixture()
    return data["scope"], {**data["observations"], "nftables": data["nftables"]}


def test_fixture_uci_network_parses_in_order_with_values():
    sections, errors = parse_uci_export(fixture()["observations"]["uci_network"])

    assert errors == []
    assert [(s["type"], s["name"]) for s in sections] == [
        ("interface", "loopback"), ("globals", "globals"), ("device", None), ("interface", "lan")]
    assert sections[0]["lists"]["ipaddr"] == ["127.0.0.1/8"]
    assert sections[2]["lists"]["ports"] == ["eth0"]
    assert sections[3]["options"] == {"device": "br-lan", "proto": "dhcp"}


def test_fixture_uci_firewall_keeps_repeated_lists_and_rule_order():
    sections, errors = parse_uci_export(fixture()["observations"]["uci_firewall"])

    assert errors == []
    assert sections[0]["type"] == "defaults" and sections[0]["options"]["input"] == "REJECT"
    rules = [s for s in sections if s["type"] == "rule"]
    assert rules[0]["options"]["name"] == "Allow-DHCP-Renew"
    mld = next(r for r in rules if r["options"]["name"] == "Allow-MLD")
    assert mld["lists"]["icmp_type"] == ["130/0", "131/0", "132/0", "143/0"]
    assert [s["options"]["name"] for s in sections if s["type"] == "zone"] == ["lan", "wan"]


def test_uci_parser_handles_quoting_comments_and_unknown_types():
    text = "\n".join([
        "package demo", "", "# a comment",
        "config vendor_thing 'one'", "\toption plain value", '\toption dq "two words"',
        "\toption sq 'it works'", "\tlist item 'a'", "\tlist item b",
        "config anonymous_type",
    ])
    sections, errors = parse_uci_export(text)

    assert errors == []
    assert sections[0] == {"type": "vendor_thing", "name": "one",
                           "options": {"plain": "value", "dq": "two words", "sq": "it works"},
                           "lists": {"item": ["a", "b"]}}
    assert sections[1]["type"] == "anonymous_type" and sections[1]["name"] is None


def test_uci_parser_empty_and_garbage_input_report_errors_without_raising():
    assert parse_uci_export("") == ([], [])
    assert parse_uci_export(None) == ([], [])
    sections, errors = parse_uci_export("package x\nconfig a 'b'\n\toption k 'unterminated\nnonsense here\n\toption")
    assert [s["type"] for s in sections] == ["a"]
    assert len(errors) == 3
    orphan_sections, orphan_errors = parse_uci_export("option k 'v'")
    assert orphan_sections == [] and orphan_errors


def test_complete_snapshot_from_fixture_separates_persistent_and_runtime_state():
    scope, obs = observations()
    snapshot = import_openwrt(obs, scope=scope, observed_at=OBSERVED_AT)

    assert snapshot["evidence"]["status"] == "complete"
    assert snapshot["evidence"]["errors"] == []
    assert snapshot["evidence"]["raw"] == obs
    assert [i["name"] for i in snapshot["interfaces"]] == ["loopback", "lan"]
    lan = snapshot["interfaces"][1]
    assert lan["raw"]["uci"]["options"]["proto"] == "dhcp"
    assert lan["raw"]["ubus"]["interface"] == "lan"
    assert {s["type"] for s in snapshot["persistent"]["uci_firewall"]} >= {"defaults", "zone", "rule"}
    assert snapshot["runtime"]["nftables"] == obs["nftables"]
    assert {e["namespace"] for e in snapshot["extensions"]} == {"openwrt:uci-firewall", "linux:nftables"}


def test_policy_stays_unknown_and_analysis_indeterminate():
    scope, obs = observations()
    snapshot = import_openwrt(obs, scope=scope, observed_at=OBSERVED_AT)

    assert snapshot["policy"] == {"default": "unknown", "rules": []}
    assert snapshot["operation_support"] == {}
    for operation in ("isolate", "allow-traffic"):
        assert analyze(snapshot, now=OBSERVED_AT, operation=operation).status.value == "indeterminate"


def test_missing_sections_make_snapshot_partial_with_reasons():
    scope, obs = observations()
    cases = {
        "uci_firewall": "uci firewall observation unavailable",
        "uci_network": "uci network observation unavailable",
        "ubus_network_interface": "ubus network interface observation unavailable",
    }
    for key, message in cases.items():
        partial = {k: v for k, v in obs.items() if k != key}
        snapshot = import_openwrt(partial, scope=scope, observed_at=OBSERVED_AT)
        assert snapshot["evidence"]["status"] == "partial"
        assert message in snapshot["evidence"]["errors"]

    no_nft = {k: v for k, v in obs.items() if k != "nftables"}
    snapshot = import_openwrt(no_nft, scope=scope, observed_at=OBSERVED_AT)
    assert snapshot["evidence"]["status"] == "partial"
    assert any(e.startswith("nftables") for e in snapshot["evidence"]["errors"])


def test_uci_parse_errors_make_snapshot_partial():
    scope, obs = observations()
    broken = {**obs, "uci_firewall": obs["uci_firewall"] + "\nthis is not uci\n"}
    snapshot = import_openwrt(broken, scope=scope, observed_at=OBSERVED_AT)

    assert snapshot["evidence"]["status"] == "partial"
    assert any(e.startswith("uci firewall line") for e in snapshot["evidence"]["errors"])
    assert snapshot["persistent"]["uci_firewall"]


def test_unavailable_when_no_observations():
    for empty in (None, {}):
        snapshot = import_openwrt(empty, scope="vm:x", observed_at=OBSERVED_AT)
        assert snapshot["evidence"]["status"] == "unavailable"
        assert snapshot["interfaces"] == []
        assert snapshot["policy"] == {"default": "unknown", "rules": []}


def test_supported_operations_have_no_apply_or_lowering():
    operations = supported_operations()

    assert set(operations.values()) <= {"fixture-only", "unsupported"}
    assert operations["apply-uci"] == "unsupported"
    assert operations["lower-firewall"] == "unsupported"
