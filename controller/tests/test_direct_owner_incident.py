import pytest

from controller.direct_owner_incident import DirectOwnerIncidents, Scope


SCOPE = Scope("owner", "peer", "home/server#boot-7", "outside-lan", "vpn")


def test_direct_owner_lifecycle_and_provenance(tmp_path):
    db = tmp_path / "incidents.db"
    store = DirectOwnerIncidents(db, SCOPE)
    signal = {"sequence": 1, "observed_at": 10, "result": "unreachable"}
    with pytest.raises(PermissionError, match="Observation denied"):
        store.observe("stranger", **signal)
    assert store.observe("peer", **signal)
    store = DirectOwnerIncidents(db, SCOPE)
    assert store.observe("peer", **signal)
    with pytest.raises(ValueError, match="key reused"):
        store.observe("peer", **(signal | {"result": "reachable"}))
    assert store.dispatch_one() == "accepted-locally"
    assert store.dispatch_one() is None
    assert store.inbox("owner") == [{"incident_id": 1, "notice": "observer-reports-unreachable"}]
    with pytest.raises(PermissionError, match="Incident access denied"):
        store.inbox("peer")
    with pytest.raises(PermissionError, match="Incident access denied"):
        store.inspect("stranger", 1)
    ack = {"action": "acknowledged", "request_id": "ack-1", "at": 11, "reason": "taking responsibility"}
    with pytest.raises(PermissionError, match="Incident access denied"):
        store.transition("peer", 1, **ack)
    assert store.transition("owner", 1, **ack)
    assert not store.transition("owner", 1, **ack)
    assert store.observe("peer", sequence=2, observed_at=12, result="observer-unavailable")
    assert store.inspect("owner", 1)["status"] == "acknowledged"
    assert store.observe("peer", sequence=3, observed_at=14, result="reachable")
    assert store.transition("owner", 1, action="resolved", request_id="resolve-1", at=15, reason="reachability restored")
    store = DirectOwnerIncidents(db, SCOPE)
    assert store.observe("peer", **signal)
    assert store.observe("peer", sequence=5, observed_at=14, result="unreachable")
    assert not store.observe("peer", sequence=4, observed_at=16, result="unreachable")
    assert store.inspect("owner", 2) is None
    assert store.observe("peer", sequence=6, observed_at=17, result="unreachable")
    assert store.transition("owner", 2, **(ack | {"request_id": "ack-2", "at": 18}))
    assert store.dispatch_one() is None
    first = store.inspect("owner", 1)
    assert first["scope"] == vars(SCOPE)
    assert [row["result"] for row in first["observations"]] == ["unreachable", "observer-unavailable", "reachable"]
    assert [(row["action"], row["actor"]) for row in first["transitions"]] == [
        ("acknowledged", "owner"), ("resolved", "owner"),
    ]
    second = store.inspect("owner", 2)
    assert (second["recurrence_of"], second["trigger_sequence"], second["delivery"]) == (1, 6, "cancelled")
    with pytest.raises(ValueError, match="different scope"):
        DirectOwnerIncidents(db, Scope("stranger", "peer", SCOPE.subject, SCOPE.vantage, SCOPE.path))


def test_bounded_retry_and_uncertain_dispatch_survive_restart(tmp_path, monkeypatch):
    db = tmp_path / "incidents.db"
    store = DirectOwnerIncidents(db, SCOPE)
    assert store.observe("peer", sequence=1, observed_at=10, result="unreachable")

    # False is the fixture adapter's definitive no-write outcome.
    for expected in ("pending", "pending", "exhausted"):
        store = DirectOwnerIncidents(db, SCOPE)
        monkeypatch.setattr(store, "_write_local_notice", lambda db, incident_id: False)
        assert store.dispatch_one() == expected
    assert store.dispatch_one() is None
    assert [row["outcome"] for row in store.inspect("owner", 1)["delivery_attempts"]] == ["not-accepted"] * 3
    assert store.transition("owner", 1, action="resolved", request_id="resolve-1", at=11, reason="verified separately")
    assert store.observe("peer", sequence=2, observed_at=12, result="unreachable")

    def interrupt_after_reservation(db, incident_id):
        # Simulate interruption after the inbox insert but before commit/receipt.
        db.execute("INSERT INTO inbox VALUES (?, ?)", (incident_id, SCOPE.owner))
        raise RuntimeError("interrupted before clean receipt")

    monkeypatch.setattr(store, "_write_local_notice", interrupt_after_reservation)
    with pytest.raises(RuntimeError, match="interrupted"):
        store.dispatch_one()
    store = DirectOwnerIncidents(db, SCOPE)
    assert store.dispatch_one() is None
    assert store.inbox("owner") == []
    assert store.inspect("owner", 2)["delivery"] == "uncertain"
    assert store.inspect("owner", 2)["delivery_attempts"] == [
        {"incident_id": 2, "attempt": 1, "outcome": "uncertain"},
    ]
