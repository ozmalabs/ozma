"""Local display asset cache sync and signature verification."""

from __future__ import annotations

import base64
import hashlib
import hmac
import json
from pathlib import Path
from types import SimpleNamespace

import pytest

_REPO_ROOT = Path(__file__).resolve().parents[3]
_CONTROLLER = _REPO_ROOT / "controller"
import sys
if str(_CONTROLLER) not in sys.path:
    sys.path.insert(0, str(_CONTROLLER))

from asset_repository import AssetRepository, AssetSignatureError, AssetSyncPolicy  # noqa: E402
from asset_trust import canonical_index_payload, canonical_json  # noqa: E402

pytestmark = pytest.mark.unit
_KEY = b"local-index-signing-key"


def _index() -> dict:
    entry = {
        "id": "org.ozma.widgets.local-fixture",
        "type": "widget_pack",
        "name": "Local Fixture",
        "version": "2.1.0",
        "schema": "org.ozma.asset-pack/1",
        "license": "MIT",
        "assets": [],
    }
    unsigned = {
        "schema": "org.ozma.asset-index/1",
        "channel": "stable",
        "generated_at": "2026-02-01T00:00:00+00:00",
        "entries": [entry],
    }
    content_hash = hashlib.sha256(canonical_json(unsigned["entries"])).hexdigest()
    unsigned["content_hash"] = content_hash
    unsigned["etag"] = f'"{content_hash}"'
    signature = hmac.new(_KEY, canonical_index_payload(unsigned), hashlib.sha256).digest()
    return {
        **unsigned,
        "signature": {
            "algorithm": "hmac-sha256",
            "key_id": "local-test",
            "value": base64.b64encode(signature).decode("ascii"),
        },
    }


def _repository(tmp_path) -> AssetRepository:
    def verify(payload: bytes, signature: str, _files) -> bool:
        expected = hmac.new(_KEY, payload, hashlib.sha256).digest()
        try:
            return hmac.compare_digest(expected, base64.b64decode(signature, validate=True))
        except ValueError:
            return False

    return AssetRepository(
        packs_dir=tmp_path / "packs",
        cache_dir=tmp_path / "cache",
        allow_unsigned=False,
        signature_verifier=verify,
    )


def test_signed_local_index_loads_into_repository(tmp_path) -> None:
    index = _index()
    body = json.dumps(index, sort_keys=True, separators=(",", ":")).encode()
    repo = _repository(tmp_path)

    def transport(url, headers=None):
        return SimpleNamespace(status_code=200, headers={"ETag": index["etag"]}, content=body)

    result = repo.sync("https://widgets.test/index/stable", transport=transport,
                       policy={"mode": "full", "verify_signatures": True})

    assert result["synced"] is True
    assert result["updated"] is True
    assert repo.index.etag == index["etag"]
    assert repo.index.signature_meta.get("key_id") == "local-test"
    entry = repo.index.entry("org.ozma.widgets.local-fixture")
    assert entry is not None
    assert entry.version == "2.1.0"
    assert entry.license == "MIT"


def test_tampered_signed_index_is_rejected(tmp_path) -> None:
    index = _index()
    index["entries"][0]["name"] = "Tampered"
    body = json.dumps(index, sort_keys=True, separators=(",", ":")).encode()
    repo = _repository(tmp_path)

    def transport(url, headers=None):
        return SimpleNamespace(status_code=200, headers={}, content=body)

    with pytest.raises(AssetSignatureError):
        repo.sync("https://widgets.test/index/stable", transport=transport,
                  policy={"mode": "full", "verify_signatures": True})


def test_unsigned_index_is_rejected_when_policy_requires_signatures(tmp_path) -> None:
    index = _index()
    unsigned = {key: value for key, value in index.items() if key != "signature"}
    body = json.dumps(unsigned, sort_keys=True, separators=(",", ":")).encode()
    repo = _repository(tmp_path)

    def transport(url, headers=None):
        return SimpleNamespace(status_code=200, headers={}, content=body)

    with pytest.raises(AssetSignatureError):
        repo.sync("https://widgets.test/index/stable", transport=transport,
                  policy=AssetSyncPolicy(mode="full", verify_signatures=True))


def test_304_keeps_the_cached_index(tmp_path) -> None:
    index = _index()
    repo = _repository(tmp_path)
    repo.index.etag = index["etag"]

    def transport(url, headers=None):
        assert headers.get("If-None-Match") == index["etag"]
        return SimpleNamespace(status_code=304, headers={}, content=b"")

    result = repo.sync("https://widgets.test/index/stable", transport=transport,
                       policy={"mode": "full", "verify_signatures": True})

    assert result["synced"] is False
    assert result["not_modified"] is True
    assert repo.index.etag == index["etag"]
