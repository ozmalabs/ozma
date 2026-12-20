from __future__ import annotations

import pytest

from controller.media_contracts import (
    CapabilityEvidence,
    CapabilityStatus,
    EvidenceKind,
    ProviderCapability,
    ProviderContract,
    UpdateMode,
    repository_baseline_contracts,
)


def test_provider_contract_serializes_versioned_scoped_evidence():
    contract = ProviderContract(
        provider="jellyfin",
        revision="adapter-1",
        capabilities=(ProviderCapability(
            operation="read_catalog",
            profile="user-scoped-search",
            status=CapabilityStatus.limited,
            media_types=("movie", "series"),
            auth_scopes=("catalog.read", "availability.read"),
            state_authority="jellyfin",
            update_mode=UpdateMode.request,
            limitations=("Interactive search only; no durable ingestion cursor.",),
            evidence=(CapabilityEvidence(
                EvidenceKind.repository,
                "controller/media_router.py:search_jellyfin",
            ),),
        ),),
    )

    data = contract.to_dict()

    assert data["contract_version"] == 1
    assert data["provider"] == "jellyfin"
    capability = data["capabilities"][0]
    assert capability["status"] == "limited"
    assert capability["auth_scopes"] == ["catalog.read", "availability.read"]
    assert capability["evidence"][0]["kind"] == "repository"
    assert "credential" not in str(data).casefold()


def test_polling_capability_requires_interval_and_only_polling_uses_interval():
    with pytest.raises(ValueError):
        ProviderCapability("observe_session", CapabilityStatus.limited, update_mode=UpdateMode.poll)
    with pytest.raises(ValueError):
        ProviderCapability(
            "observe_session", CapabilityStatus.limited,
            poll_interval_seconds=15, update_mode=UpdateMode.event,
        )

@pytest.mark.parametrize(
    "field,value",
    [
        ("poll_interval_seconds", True),
        ("poll_interval_seconds", float("nan")),
        ("poll_interval_seconds", float("inf")),
        ("poll_interval_seconds", 10**400),
        ("typical_latency_ms", float("-inf")),
        ("requests_per_minute", True),
        ("requests_per_minute", 1.5),
    ],
)
def test_capability_rejects_nonfinite_or_wrong_type_numeric_evidence(field, value):
    with pytest.raises(ValueError):
        ProviderCapability(
            "observe_session", CapabilityStatus.limited,
            **{
                "update_mode": UpdateMode.poll,
                "poll_interval_seconds": 10,
                "typical_latency_ms": 15,
                "requests_per_minute": 30,
                field: value,
            },
        )



def test_contract_rejects_duplicate_profiles_and_unknown_version():
    capability = ProviderCapability("search", CapabilityStatus.supported)
    with pytest.raises(ValueError):
        ProviderContract("provider", "1", (capability, capability))
    with pytest.raises(ValueError):
        ProviderContract("provider", "1", (capability,), contract_version=99)


def test_repository_baseline_keeps_provider_authority_and_qualification_separate():
    contracts = {item.provider: item for item in repository_baseline_contracts()}

    assert set(contracts) == {"jellyfin", "seerr", "radarr", "kodi", "plex", "ffmpeg"}
    jellyfin = {item.operation: item for item in contracts["jellyfin"].capabilities}
    assert jellyfin["play"].status == CapabilityStatus.delegated
    assert jellyfin["play"].state_authority == "jellyfin"
    assert jellyfin["read_catalog"].status == CapabilityStatus.supported
    assert jellyfin["read_catalog"].update_mode == UpdateMode.cursor
    ffmpeg = {item.operation: item for item in contracts["ffmpeg"].capabilities}
    assert ffmpeg["transcode"].status == CapabilityStatus.limited
    assert all(evidence.kind == EvidenceKind.repository for item in jellyfin.values() for evidence in item.evidence)
    assert all(not item.evidence or all(
        evidence.kind != EvidenceKind.client_qualification
        for evidence in item.evidence
    ) for contract in contracts.values() for item in contract.capabilities)


def test_minimum_request_limit():
    capability = ProviderCapability("search", CapabilityStatus.supported, requests_per_minute=1)
    assert capability.to_dict()["requests_per_minute"] == 1
    with pytest.raises(ValueError):
        ProviderCapability("search", CapabilityStatus.supported, requests_per_minute=0)
