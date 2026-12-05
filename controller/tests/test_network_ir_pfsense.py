import json
import re
from pathlib import Path

from controller.network_ir.linux import import_nftables, import_rtnetlink

FIXTURE = Path(__file__).parents[1] / "network_ir" / "fixtures" / "pfsense-2.7.2-amd64-2026-12-03.json"
OBSERVED_AT = "2026-12-03T23:30:00Z"

def case():
    return json.loads(FIXTURE.read_text())

def test_pfsense_has_no_json_inventory_so_linux_importers_report_unavailable():
    data = case()
    assert data["observations"]["ip_json"]["available"] is False
    rtnetlink = import_rtnetlink(None, scope=data["scope"], observed_at=OBSERVED_AT)
    nftables = import_nftables(None, scope=data["scope"], observed_at=OBSERVED_AT)

    assert rtnetlink["evidence"]["status"] == data["expected"]["rtnetlink_status"]
    assert nftables["evidence"]["status"] == data["expected"]["nftables_status"]
    assert rtnetlink["interfaces"] == []
    assert rtnetlink["policy"] == {"default": data["expected"]["pf_policy_default"], "rules": []}

def test_provenance_labels_fixture_only_and_records_verified_media():
    prov = case()["provenance"]
    assert prov["target"]["version"] == "2.7.2-RELEASE"
    assert "bc3ee3d82b8195387114a64c3398505f238a6cb5393ae9b2d45d1bf9408ed192" in prov["target"]["image"]
    assert "Sanitized transcription" in prov["limitations"]
    assert "not a live collector" in prov["limitations"]

def test_pf_rules_are_kept_opaque_and_match_recorded_counts():
    obs = case()["observations"]
    expected = case()["expected"]

    assert len(obs["pf"]["main_rules"]) == expected["main_rule_count"]
    assert len(obs["pf"]["nat_rules"]) == expected["nat_rule_count"]
    assert all(isinstance(rule, str) for rule in obs["pf"]["main_rules"])
    assert obs["pf"]["main_rules"][-2:] == ['anchor "userrules/*" all', 'anchor "tftp-proxy/*" all']
    assert obs["pf"]["anchors_before"] == [
        "ipsec", "natearly", "natrules", "openvpn", "tftp-proxy", "userrules",
    ]

def test_interfaces_match_assignment_and_config_xml():
    data = case()
    obs = data["observations"]
    names = [i["name"] for i in obs["ifconfig"]]
    assert "vtnet0" in names
    assert data["provenance"]["target"]["interfaces_assigned"].startswith("WAN only")
    assert "<if>vtnet0</if>" in obs["config_xml"]["interfaces_xml"]
    assert "<lan>" not in obs["config_xml"]["interfaces_xml"]
    assert obs["config_xml"]["filter_xml"].count("<rule>") == data["expected"]["config_filter_rule_count"]
    assert obs["config_xml"]["nat_section_present"] is False

def test_config_xml_lan_rules_without_lan_interface_are_recorded_not_resolved():
    # config.xml holds factory LAN rules but no LAN is assigned; pf shows none of them.
    obs = case()["observations"]
    assert "<interface>lan</interface>" in obs["config_xml"]["filter_xml"]
    assert not any("lan" in rule.lower() for rule in obs["pf"]["main_rules"])

def test_guest_only_anchor_write_was_unattached_and_cleaned_up():
    write = case()["observations"]["guest_only_write"]
    assert len(write["anchor_rules_during"]) == case()["expected"]["anchor_rule_count_during"]
    assert "ozma-nettest" in write["anchors_during"]
    assert write["anchor_attached_to_main_ruleset"] is False
    assert write["main_ruleset_changed_during"] is False
    assert write["config_xml_changed_during"] is False
    assert "ozma-nettest" not in write["cleanup"]["anchors_after"]
    assert write["cleanup"]["main_ruleset_unchanged"] is True
    assert write["cleanup"]["config_xml_unchanged"] is True

def test_fixture_contains_no_mac_eui64_device_id_or_secret_sections():
    text = FIXTURE.read_text().lower()
    assert not re.search(r"(?:[0-9a-f]{2}:){5}[0-9a-f]{2}", text)
    assert "5054:ff" not in text
    assert "fe80::5054" not in text
    assert "758eae5e5bef1fe3786d" not in text
    for marker in ("bcrypt-hash", "<password>", "<prv>", "<crt>", "<authorizedkeys>", "<pre-shared-key>"):
        assert marker not in text
