"""Evaluate only the bounded, synthetic N3 flow vector, without provider I/O."""

from typing import Any

from .model import FlowFinding, OperationResult, OperationStatus, Residual, evidence_is_fresh


FLOW_OPERATIONS = {"display-flow", "management-isolation"}
VECTOR_VERSION = "network-flow-fixture-experimental-1"
BASIS = "synthetic-inference"


def _selector_supported(selector: Any) -> bool:
    if not isinstance(selector, dict):
        return False
    if set(selector) - {"source", "destination", "profile", "transport", "destination_port"}:
        return False
    if selector.get("profile") != "ipv4" or not all(
        isinstance(selector.get(key), str) and selector[key]
        for key in ("source", "destination")
    ):
        return False
    if "destination_port" in selector:
        port = selector["destination_port"]
        return selector.get("transport") in ("tcp", "udp") and type(port) is int and 1 <= port <= 65535
    return "transport" not in selector or selector["transport"] in ("tcp", "udp")


def _infer_verdict(selector: dict[str, Any], policy: dict[str, Any]) -> tuple[str, str] | None:
    if set(policy) != {"rules", "default"} or policy["default"] not in ("permitted", "denied"):
        return None
    rules = policy["rules"]
    if not isinstance(rules, list):
        return None
    # A rule with unmodelled semantics must not disappear from the ordered list.
    for rule in rules:
        if (not isinstance(rule, dict) or set(rule) != {"selector", "verdict"}
                or rule["verdict"] not in ("permitted", "denied")
                or not _selector_supported(rule["selector"])):
            return None
    for index, rule in enumerate(rules):
        predicates = rule["selector"]
        if any(key in selector and selector[key] != value for key, value in predicates.items()):
            continue
        if predicates.keys() - selector.keys():
            # The rule overlaps part of a broader query. This evaluator cannot
            # split the requested class into disjoint sub-classes.
            return None
        return rule["verdict"], f"rule:{index}"
    return policy["default"], "default"


def evaluate_fixture_flow(
    snapshot: dict[str, Any], vector: dict[str, Any] | None, *,
    operation: str, now: str, refresh_failed: bool,
) -> OperationResult:
    def unknown(coverage: str, reason: str, *, synthetic: bool = False) -> OperationResult:
        return OperationResult(
            operation, OperationStatus.INDETERMINATE,
            (Residual(operation, reason, "Provide complete, fresh scoped flow evidence."),),
            FlowFinding("indeterminate", coverage, BASIS if synthetic else None),
        )

    if vector is None:
        return unknown("unknown", "No explicit end-to-end flow evidence is available for this scope.")
    if vector.get("version") != VECTOR_VERSION or vector.get("scope") != snapshot["scope"]:
        return unknown("unknown", "Flow evidence version or scope does not match.", synthetic=True)

    evidence = snapshot["evidence"]
    if evidence.get("status") == "unavailable" or evidence.get("scope") != snapshot["scope"]:
        return unknown("unknown", "Provider inventory is unavailable for this scope.", synthetic=True)
    if refresh_failed or evidence.get("status") != "complete" or not evidence_is_fresh(evidence, now):
        return unknown("partial", "Provider inventory is incomplete, stale, or failed to refresh.", synthetic=True)
    if any(extension.get("critical") for extension in snapshot.get("extensions", [])):
        return unknown("partial", "Unknown critical extension affects flow semantics.", synthetic=True)

    selectors, paths, attachments, policy = (
        vector.get(key) for key in ("selectors", "paths", "attachments", "policy")
    )
    if not all(isinstance(section, dict) for section in (selectors, paths, attachments, policy)):
        return unknown("partial", "A required section of the flow vector is missing or malformed.", synthetic=True)
    selector = selectors.get(operation)
    if not _selector_supported(selector):
        return unknown("partial", "The scoped flow selector is absent or unsupported.", synthetic=True)
    path = paths.get(operation)
    point = vector.get("enforcement_point")
    if path != [selector["source"], point, selector["destination"]] or point != "fixture:forward":
        return unknown("partial", "No complete path through the fixture enforcement point.", synthetic=True)
    interfaces = {
        interface["resource_id"] for interface in snapshot["interfaces"]
        if interface["scope"] == snapshot["scope"]
    }
    source, destination = (attachments.get(segment) for segment in (path[0], path[-1]))
    if (not isinstance(source, str) or not isinstance(destination, str) or source == destination
            or source not in interfaces or destination not in interfaces):
        return unknown("partial", "A path attachment is missing from scoped inventory.", synthetic=True)

    decision = _infer_verdict(selector, policy)
    if decision is None:
        return unknown("partial", "Ordered policy does not cover the full flow selector with known semantics.",
                       synthetic=True)
    verdict, policy_decision = decision
    return OperationResult(operation, OperationStatus.EXACT,
                           finding=FlowFinding(verdict, "complete", BASIS, point, policy_decision))
