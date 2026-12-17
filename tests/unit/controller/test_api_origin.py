# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Validation for externally advertised controller API origins."""

import pytest

from api_origin import discovered_controller_origin, parse_https_origin
from config import Config


@pytest.mark.parametrize(
    ("value", "expected"),
    [
        ("https://ozma.example.test", "https://ozma.example.test"),
        (" https://ozma.example.test/ ", "https://ozma.example.test"),
        ("https://ozma.example.test:8443", "https://ozma.example.test:8443"),
    ],
)
def test_parse_https_origin_normalizes(value, expected):
    assert parse_https_origin(value) == expected


@pytest.mark.parametrize(
    "value",
    [
        "http://ozma.example.test",
        "https:///missing-host",
        "https://user:password@ozma.example.test",
        "https://ozma.example.test/api",
        "https://ozma.example.test?token=secret",
        "https://ozma.example.test#fragment",
        "https://ozma.example.test:99999",
    ],
)
def test_parse_https_origin_rejects_non_origin_urls(value):
    with pytest.raises(ValueError):
        parse_https_origin(value)


def test_config_reads_public_api_origin_from_environment(monkeypatch):
    monkeypatch.setenv("OZMA_API_PUBLIC_ORIGIN", "https://ozma.example.test/")
    assert Config.from_env().api_public_origin == "https://ozma.example.test"


def test_config_rejects_insecure_public_api_origin(monkeypatch):
    monkeypatch.setenv("OZMA_API_PUBLIC_ORIGIN", "http://ozma.example.test")
    with pytest.raises(ValueError, match="HTTPS origin"):
        Config.from_env()


def test_discovery_keeps_legacy_url_for_unconfigured_peer():
    assert discovered_controller_origin({}, "192.0.2.1", 7380) == "http://192.0.2.1:7380"


def test_discovery_uses_advertised_tls_origin():
    assert discovered_controller_origin(
        {"api_origin": "https://ozma.example.test"}, "192.0.2.1", 7380
    ) == "https://ozma.example.test"


def test_discovery_rejects_untrusted_non_tls_origin():
    with pytest.raises(ValueError):
        discovered_controller_origin(
            {"api_origin": "http://ozma.example.test"}, "192.0.2.1", 7380
        )


@pytest.mark.parametrize(
    "port",
    [0, 65536, -1, True, 7380.5, None, "7380x", "", " 7380", "١٢٣"],
)
def test_discovery_rejects_invalid_api_ports(port):
    with pytest.raises(ValueError):
        discovered_controller_origin({}, "192.0.2.1", port)


def test_discovery_brackets_ipv6_legacy_origin():
    assert discovered_controller_origin({}, "2001:db8::1", 7380) == "http://[2001:db8::1]:7380"
