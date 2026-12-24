import json
from pathlib import Path
import socket
import subprocess
import sys

import pytest

from scripts import prepare_media_egress as compiler


ROOT = Path(__file__).resolve().parents[2]


@pytest.fixture
def config():
    return {
        "OZMA_JELLYFIN_URL": "https://Catalog.invalid:443/",
        "OZMA_KODI_URL": "https://192.0.2.2:65535",
        "OZMA_HA_URL": "http://localhost:1",
        "seerr": {"origin": "http://[::1]:5055", "radarr_origin": "http://127.0.0.1:7878"},
        "OZMA_MEDIA_SEERR_ORIGIN": "http://[::1]:5055/",
    }


def cli(*args):
    return subprocess.run([sys.executable, compiler.__file__, *args], capture_output=True, text=True)


def test_synthetic_matches_manifest_and_handoff():
    manifest = json.loads((ROOT / "capabilities/media/manifest.json").read_text())["manifest"]
    leases = {r["id"]: r["egress"]["profile"] for r in manifest["resources"] if r["kind"] == "network"}
    ports = {"jellyfin": 8096, "seerr": 5055, "radarr": 7878, "kodi": 8080, "home-assistant": 8123}
    assert leases == {name: f"media-{name}" for name in ports}
    result = cli("--synthetic")
    assert result.returncode == 0 and not result.stderr
    assert json.loads(result.stdout) == {"egress_profiles": {
        leases[name]: [{"protocol": "http", "host": f"{name}.invalid", "port": port}]
        for name, port in ports.items()
    }}


def test_exact_offline_projection(config, tmp_path, monkeypatch):
    def forbidden(*args, **kwargs):
        pytest.fail("network access")

    monkeypatch.setattr(socket, "getaddrinfo", forbidden)
    monkeypatch.setattr(socket, "socket", forbidden)
    monkeypatch.setenv("OZMA_HA_URL", "https://other.invalid:1234")
    text = json.dumps(config)
    expected = {"egress_profiles": {
        "media-jellyfin": [{"protocol": "https", "host": "catalog.invalid", "port": 443}],
        "media-kodi": [{"protocol": "https", "host": "192.0.2.2", "port": 65535}],
        "media-home-assistant": [{"protocol": "http", "host": "localhost", "port": 1}],
        "media-seerr": [{"protocol": "http", "host": "[::1]", "port": 5055}],
        "media-radarr": [{"protocol": "http", "host": "127.0.0.1", "port": 7878}],
    }}
    assert compiler.compile_policy(text) == expected
    del config["OZMA_MEDIA_SEERR_ORIGIN"]
    path = tmp_path / "endpoints.json"
    path.write_text(json.dumps(config))
    result = cli("--config", path)
    assert result.returncode == 0 and not result.stderr
    assert json.loads(result.stdout) == expected
    assert list(tmp_path.iterdir()) == [path] and json.loads(path.read_text()) == config


@pytest.mark.parametrize("bad", [
    None, [], {}, 123, False, "", "https://a", "https://a:", "https://a:0", "https://a:01",
    "https://a:65536", "https://a:+80", "https://a:80-81", "https://a:８０", "tcp://a:443",
    "https://a:80/api", "https://a:80//", "https://a:80?", "https://a:80#", "https://a:80\n",
    "https://a\tb:80", " https://a:80", "https://a:80 ", "https://a:80\\evil", "https://a:80%2f",
    "https://u:p@a:80", "https://@a:80", "https://*.invalid:80", "https://10.0.0.0/8:80",
    "https://a..b:80", "https://a.:80", "https://-a:80", "https://a_b:80", "https://é:80",
    "https://127.1:80", "https://0177.0.0.1:80", "https://0x7f000001:80", "https://2130706433:80",
    "https://0.0.0.0:80", "https://169.254.169.254:80", "https://224.0.0.1:80", "https://[::]:80",
    "https://[::ffff:7f00:1]:80", "https://[fe80::1%25eth0]:80", "https://::1:80",
    "http://seerr.invalid:5055", "http://127.0.0.2:80", "http://localhost.invalid:80",
])
def test_invalid_origin_rejects_whole_config(config, bad):
    config["seerr"]["radarr_origin"] = bad
    with pytest.raises(ValueError):
        compiler.compile_policy(json.dumps(config))


def test_exact_fields_and_no_union(config):
    for fields in (config, config["seerr"]):
        for key in set(fields) - {"OZMA_MEDIA_SEERR_ORIGIN"}:
            value = fields.pop(key)
            with pytest.raises(ValueError):
                compiler.compile_policy(json.dumps(config))
            fields[key] = value
        fields["api_key"] = "forbidden"
        with pytest.raises(ValueError):
            compiler.compile_policy(json.dumps(config))
        del fields["api_key"]
    config["OZMA_MEDIA_SEERR_ORIGIN"] = "https://another.invalid:5055"
    with pytest.raises(ValueError):
        compiler.compile_policy(json.dumps(config))


def test_cli_fails_closed(config, tmp_path):
    path = tmp_path / "input"
    text = json.dumps(config)
    for bad in ("{", "null", text.replace('"origin":', '"origin":null,"origin":'),
                text.replace("Catalog.invalid", "user:SENTINEL@catalog.invalid")):
        path.write_text(bad)
        result = cli("--config", path)
        assert result.returncode and not result.stdout and "SENTINEL" not in result.stderr
    path.write_text(text)
    for args in ([], ["--config", path, "--synthetic"], ["--config", path, "--config", path]):
        result = cli(*args)
        assert result.returncode and not result.stdout
