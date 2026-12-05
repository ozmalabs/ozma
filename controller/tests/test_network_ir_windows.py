import json
import re
from pathlib import Path

from controller.network_ir.linux import import_nftables, import_rtnetlink

FIXTURE = Path(__file__).parents[1] / "network_ir" / "fixtures" / "windows-10.0.19045-2026-12-03.json"
OBSERVED_AT = "2026-12-03T23:30:00Z"


def case():
    return json.loads(FIXTURE.read_text())


def test_fixture_is_labeled_fixture_only_with_no_adapter():
    prov = case()["provenance"]
    assert "Sanitized transcription" in prov["limitations"]
    assert "not a live collector" in prov["limitations"]
    assert "No adapter exists" in prov["limitations"]


def test_linux_importers_report_unavailable_for_windows():
    data = case()
    rtnetlink = import_rtnetlink(None, scope=data["scope"], observed_at=OBSERVED_AT)
    nftables = import_nftables(None, scope=data["scope"], observed_at=OBSERVED_AT)
    assert rtnetlink["evidence"]["status"] == data["expected"]["rtnetlink_status"]
    assert nftables["evidence"]["status"] == data["expected"]["nftables_status"]


def test_inventory_matches_recorded_counts():
    data = case()
    obs, expected = data["observations"], data["expected"]
    assert obs["os"]["BuildNumber"] == "19045"
    assert len(obs["adapters"]) == expected["adapter_count"]
    assert len(obs["firewall_profiles"]) == expected["firewall_profile_count"]
    assert obs["firewall_rule_count"] == expected["firewall_rule_count"]
    assert len(obs["firewall_rules_sample"]) == expected["sample_size"]
    assert {r["AddressFamily"] for r in obs["ip_addresses"]} == {2, 23}


def test_missing_netnat_is_recorded_as_unavailable():
    assert case()["observations"]["net_nat"]["available"] is False


def test_guest_only_firewall_write_was_created_and_removed():
    write = case()["observations"]["guest_only_write"]
    assert write["before"]["rule"] is None
    assert write["during"]["rule"]["Name"] == "ozma-nettest-block"
    assert write["during"]["rule_count"] == write["before"]["rule_count"] + 1
    assert write["during"]["winrm_service"] == "Running"
    assert write["after"]["rule"] is None
    assert write["after"]["rule_count"] == write["before"]["rule_count"]


def test_fixture_contains_no_mac_real_address_or_secret():
    text = FIXTURE.read_text().lower()
    assert not re.search(r"(?:[0-9a-f]{2}[:-]){5}[0-9a-f]{2}", text)
    assert "192.168.122.219" not in text
    assert not re.search(r"fe80::[0-9a-f]{1,4}:[0-9a-f]{1,4}", text)
    assert "ozmanettest" not in text
    assert "s-1-5-" not in text
