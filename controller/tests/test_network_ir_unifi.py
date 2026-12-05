import json
import re
from pathlib import Path

from controller.network_ir.linux import import_nftables, import_rtnetlink

FIXTURE = Path(__file__).parents[1] / "network_ir" / "fixtures" / "unifi-os-server-5.1.42-2026-12-04.json"
OBSERVED_AT = "2026-12-04T04:00:00Z"


def case():
    return json.loads(FIXTURE.read_text())


def test_fixture_is_labeled_fixture_only_with_no_adapter():
    prov = case()["provenance"]
    assert "Sanitized transcription" in prov["limitations"]
    assert "Fixture-only, not a live collector" in prov["limitations"]
    assert "No UniFi adapter exists" in prov["limitations"]
    assert prov["target"]["devices_adopted"] == 0
    assert prov["target"]["gateway"] == "none"


def test_linux_importers_report_unavailable_for_unifi_controller():
    data = case()
    rtnetlink = import_rtnetlink(None, scope=data["scope"], observed_at=OBSERVED_AT)
    nftables = import_nftables(None, scope=data["scope"], observed_at=OBSERVED_AT)
    assert rtnetlink["evidence"]["status"] == data["expected"]["rtnetlink_status"]
    assert nftables["evidence"]["status"] == data["expected"]["nftables_status"]


def test_inventory_matches_recorded_counts():
    data = case()
    obs, expected = data["observations"], data["expected"]
    assert len(obs["networks"]) == expected["network_count"]
    assert obs["networks"][0]["ip_subnet"] == expected["default_subnet"]
    assert len(obs["devices"]) == expected["device_count"]
    assert len(obs["firewall_rules_legacy"]) == expected["legacy_rule_count"]
    assert len(obs["v2"]["firewall_policies"]) == expected["v2_policy_count"]


def test_intent_only_controller_has_no_effective_state():
    obs = case()["observations"]
    assert obs["devices"] == []
    assert {h["status"] for h in obs["health"]} == {"unknown"}


def test_guest_only_write_was_created_and_removed():
    write = case()["observations"]["guest_only_write"]
    assert write["before"] == []
    assert write["during"] == ["ozma-nettest"]
    assert write["create_status"] == 200
    assert write["delete_status"] == 200
    assert write["after"] == []


def test_fixture_contains_no_mac_identity_or_secret():
    text = FIXTURE.read_text().lower()
    assert not re.search(r"(?:[0-9a-f]{2}[:-]){5}[0-9a-f]{2}", text)
    assert not re.search(r"\b[0-9a-f]{24}\b", text)
    assert not re.search(r"fe80::", text)
    for needle in ("password", "token", "cookie", "csrf", "x_passphrase", "192.168.122."):
        assert needle not in text
