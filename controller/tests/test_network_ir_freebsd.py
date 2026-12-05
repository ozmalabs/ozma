import json
import re
from pathlib import Path

from controller.network_ir.linux import import_nftables, import_rtnetlink

FIXTURE = Path(__file__).parents[1] / "network_ir" / "fixtures" / "freebsd-15.1-amd64-2026-12-03.json"
OBSERVED_AT = "2026-12-03T06:55:00Z"

def case():
    return json.loads(FIXTURE.read_text())

def test_freebsd_has_no_json_inventory_so_linux_importers_report_unavailable():
    data = case()
    assert data["observations"]["ip_json"]["available"] is False
    rtnetlink = import_rtnetlink(None, scope=data["scope"], observed_at=OBSERVED_AT)
    nftables = import_nftables(None, scope=data["scope"], observed_at=OBSERVED_AT)

    assert rtnetlink["evidence"]["status"] == data["expected"]["rtnetlink_status"]
    assert nftables["evidence"]["status"] == data["expected"]["nftables_status"]
    assert rtnetlink["interfaces"] == []
    assert rtnetlink["policy"] == {"default": data["expected"]["pf_policy_default"], "rules": []}

def test_pf_text_observations_are_kept_opaque_and_match_recorded_counts():
    obs = case()["observations"]
    expected = case()["expected"]

    assert len(obs["pf_during_test"]["main_rules"]) == expected["main_rule_count"]
    assert len(obs["pf_during_test"]["anchor_rules"]) == expected["anchor_rule_count"]
    assert obs["pf_before"]["module_loaded"] is False
    assert obs["pf_after"]["anchor_rule_count"] == 0
    assert obs["pf_after"]["module_loaded"] is False

def test_fixture_contains_no_mac_or_eui64_link_local_addresses():
    text = FIXTURE.read_text().lower()
    assert "fe80" not in text
    assert not re.search(r"(?:[0-9a-f]{2}:){5}[0-9a-f]{2}", text)
