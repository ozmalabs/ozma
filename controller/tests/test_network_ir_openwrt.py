import json
from pathlib import Path

from controller.network_ir.linux import import_nftables, import_rtnetlink, lower_nftables
from controller.network_ir.model import analyze

FIXTURE = Path(__file__).parents[1] / "network_ir" / "fixtures" / "openwrt-25.12.6-x86-64-2026-12-03.json"
OBSERVED_AT = "2026-12-03T06:00:00Z"


def case():
    return json.loads(FIXTURE.read_text())


def test_openwrt_busybox_ip_without_json_is_unavailable_not_guessed():
    data = case()
    assert data["observations"]["ip_json"]["available"] is False
    snapshot = import_rtnetlink(None, scope=data["scope"], observed_at=OBSERVED_AT)

    assert snapshot["evidence"]["status"] == data["expected"]["rtnetlink_status"]
    assert snapshot["interfaces"] == []
    assert snapshot["operation_support"] == {}
    assert snapshot["policy"] == {"default": "unknown", "rules": []}


def test_openwrt_fw4_ruleset_imports_as_opaque_linux_nftables_evidence():
    data = case()
    snapshot = import_nftables(data["nftables"], scope=data["scope"], observed_at=OBSERVED_AT)

    assert snapshot["evidence"]["status"] == data["expected"]["nftables_status"]
    assert snapshot["evidence"]["raw"] == data["nftables"]
    assert snapshot["policy"] == {"default": "unknown", "rules": []}
    assert lower_nftables(snapshot)["status"] == data["expected"]["nftables_lowering"]
    assert analyze(snapshot, now=OBSERVED_AT, operation="isolate").status.value == \
        data["expected"]["nftables_policy_analysis"]

    items = data["nftables"]["nftables"]
    tables = [i["table"] for i in items if "table" in i]
    assert [t["name"] for t in tables] == [data["expected"]["nft_table"]]
    input_chain = next(i["chain"] for i in items if i.get("chain", {}).get("name") == "input")
    assert input_chain["policy"] == data["expected"]["nft_input_policy"]


def test_openwrt_uci_and_ubus_data_stay_opaque_persistent_vs_runtime_views():
    data = case()
    observations = data["observations"]

    assert f"option input '{data['expected']['uci_firewall_defaults_input']}'" in observations["uci_firewall"]
    assert "option proto 'dhcp'" in observations["uci_network"]
    assert "dhcp_default_duid" not in observations["uci_network"]
    assert all("address" not in item for item in observations["ubus_network_interface"])
    assert {item["interface"] for item in observations["ubus_network_interface"]} == {"lan", "loopback"}
    # nft policy "drop" is observed runtime state; it is not mapped into the IR policy.
    snapshot = import_nftables(data["nftables"], scope=data["scope"], observed_at=OBSERVED_AT)
    assert snapshot["policy"]["default"] == "unknown"
