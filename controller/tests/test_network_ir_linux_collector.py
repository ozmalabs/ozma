import json
from pathlib import Path

from controller.network_ir import linux_collector as collector
from controller.network_ir.linux import import_nftables, import_rtnetlink

FIXTURE = (Path(__file__).parents[1] / "network_ir" / "fixtures"
           / "linux-live-debian12-empty-error-2026-12-03.json")
DATA = json.loads(FIXTURE.read_text())
NOW = "2026-12-03T16:30:00Z"
SCOPE = "vm:debian12:netns-empty"


def fake_runner(results, calls=None):
    """results maps argv tuples to (code, stdout, stderr); unknown argv fails the test."""
    def run(argv):
        if calls is not None:
            calls.append(list(argv))
        return results[tuple(argv)]
    return run


def fixture_results(overrides=None):
    results = {tuple(c["argv"]): (c["exit_code"], c["stdout"], c["stderr"])
               for c in DATA["commands"].values()}
    results.update(overrides or {})
    return results


def test_collector_runs_only_the_fixed_read_only_commands():
    calls = []
    collector.collect_rtnetlink(fake_runner(fixture_results(), calls))
    collector.collect_nftables(SCOPE, fake_runner(fixture_results(), calls))
    assert calls == [collector.READ_COMMANDS[k] for k in ("links", "addresses", "routes", "nftables")]
    for argv in calls:
        assert argv[0] in ("ip", "nft")
        assert not {"add", "del", "delete", "flush", "set", "-f"} & set(argv)


def test_empty_namespace_output_imports_complete_and_matches_fixture_case():
    raw, errors = collector.collect_rtnetlink(fake_runner(fixture_results()))
    assert errors == []
    case = next(c for c in DATA["cases"] if c["id"] == "netns-empty")
    assert raw["links"] == case["rtnetlink"]["links"]
    assert raw["routes"] == []
    snapshot = import_rtnetlink(raw, scope=SCOPE, observed_at=NOW)
    assert snapshot["evidence"]["status"] == "complete"
    nft_raw, nft_errors = collector.collect_nftables(SCOPE, fake_runner(fixture_results()))
    assert nft_errors == []
    assert import_nftables(nft_raw, scope=SCOPE, observed_at=NOW)["evidence"]["status"] == "complete"


def test_failed_route_command_gives_partial_import_with_error_recorded():
    bad = DATA["failures"]["route-bad-table"]
    route_argv = tuple(collector.READ_COMMANDS["routes"])
    raw, errors = collector.collect_rtnetlink(
        fake_runner(fixture_results({route_argv: (bad["exit_code"], bad["stdout"], bad["stderr"])})))
    assert "routes" not in raw
    assert len(errors) == 1 and "exited 2" in errors[0] and "FIB table" in errors[0]
    snapshot = import_rtnetlink(raw, scope="vm:x", observed_at=NOW)
    assert snapshot["evidence"]["status"] == "partial"
    assert snapshot["operation_support"] == {}


def test_all_rtnetlink_commands_failing_gives_unavailable():
    results = {tuple(argv): (1, "", "boom") for argv in collector.READ_COMMANDS.values()}
    raw, errors = collector.collect_rtnetlink(fake_runner(results))
    assert raw is None and len(errors) == 3
    assert import_rtnetlink(raw, scope="vm:x", observed_at=NOW)["evidence"]["status"] == "unavailable"


def test_invalid_json_and_non_list_are_errors_not_empty_data():
    argv = tuple(collector.READ_COMMANDS["links"])
    raw, errors = collector.collect_rtnetlink(fake_runner(fixture_results({argv: (0, "[", "")})))
    assert "links" not in raw and "invalid JSON" in errors[0]
    raw, errors = collector.collect_rtnetlink(fake_runner(fixture_results({argv: (0, "{}", "")})))
    assert "links" not in raw and "not a list" in errors[0]


def test_nft_command_not_found_gives_partial_with_error_in_raw():
    bad = DATA["failures"]["nft-not-found"]
    argv = tuple(collector.READ_COMMANDS["nftables"])
    raw, errors = collector.collect_nftables(
        SCOPE, fake_runner({argv: (bad["exit_code"], bad["stdout"], bad["stderr"])}))
    assert "nftables" not in raw and "exited 127" in raw["error"] and errors == [raw["error"]]
    snapshot = import_nftables(raw, scope=SCOPE, observed_at=NOW)
    assert snapshot["evidence"]["status"] == "partial"
    assert snapshot["extensions"] == []


def test_nft_json_without_ruleset_list_is_an_error():
    argv = tuple(collector.READ_COMMANDS["nftables"])
    raw, errors = collector.collect_nftables(SCOPE, fake_runner({argv: (0, '{"x": 1}', "")}))
    assert errors and "error" in raw


def test_subprocess_runner_maps_missing_binary_to_127_without_a_shell():
    code, out, err = collector.subprocess_runner(["ozma-no-such-binary-xyz"])
    assert (code, out) == (127, "") and err
