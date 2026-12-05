import json
import re
from pathlib import Path

from controller.network_ir.linux import import_nftables, import_rtnetlink

FIXTURE = Path(__file__).parents[1] / "network_ir" / "fixtures" / "opnsense-26.7-amd64-2026-12-03.json"
OBSERVED_AT = "2026-12-03T23:25:00Z"


def case():
    return json.loads(FIXTURE.read_text())


def test_opnsense_has_no_json_inventory_so_linux_importers_report_unavailable():
    data = case()
    assert data["observations"]["ip_json"]["available"] is False
    rtnetlink = import_rtnetlink(None, scope=data["scope"], observed_at=OBSERVED_AT)
    nftables = import_nftables(None, scope=data["scope"], observed_at=OBSERVED_AT)

    assert rtnetlink["evidence"]["status"] == data["expected"]["rtnetlink_status"]
    assert nftables["evidence"]["status"] == data["expected"]["nftables_status"]
    assert rtnetlink["interfaces"] == []
    assert rtnetlink["policy"] == {"default": data["expected"]["pf_policy_default"], "rules": []}


def test_pf_rules_are_kept_opaque_and_match_recorded_counts():
    data = case()
    rules = data["observations"]["pf_rules"]
    expected = data["expected"]

    assert len(rules) == expected["main_rule_count"]
    assert sum(r.startswith("block ") for r in rules) == expected["block_rule_count"]
    assert sum(r.startswith("pass ") for r in rules) == expected["pass_rule_count"]
    assert sum(" quick " in r for r in rules) == expected["quick_rule_count"]
    assert len(data["observations"]["pf_nat"]) == expected["nat_line_count"]
    assert all(isinstance(r, str) for r in rules)


def test_factory_default_has_lan_only_and_no_user_filter_or_wan():
    obs = case()["observations"]
    assert [i["name"] for i in obs["ifconfig"] if i.get("inet")] == ["vtnet0", "lo0"]
    assert obs["config_xml"]["interfaces"]["wan_assigned"] is False
    assert obs["config_xml"]["filter"]["rule_count"] == 0
    assert obs["ip_forwarding"] == 1


def test_guest_write_test_left_no_anchor_behind():
    test = case()["observations"]["pf_write_test"]
    expected = case()["expected"]

    assert len(test["during"]["anchor_rules"]) == expected["anchor_rule_count_during"]
    assert test["during"]["main_ruleset_lines_mentioning_anchor"] == 0
    assert test["after"]["anchor_rules"] == 0
    assert test["after"]["anchor_listed"] is False
    assert test["after"]["config_xml_md5_unchanged"] is True
    assert test["after"]["main_ruleset_lines"] == expected["main_rule_count"]


def test_fixture_is_labelled_fixture_only_and_has_no_mac_or_secrets():
    data = case()
    limitations = data["provenance"]["limitations"].lower()
    assert "not live-collector support" in limitations
    text = FIXTURE.read_text().lower()
    assert not re.search(r"(?:[0-9a-f]{2}:){5}[0-9a-f]{2}", text)
    assert not re.search(r"fe80::[0-9a-f]+:[0-9a-f]+:[0-9a-f]+", text)
    assert "password" not in text.replace("default credentials", "")
    assert "-----begin" not in text
