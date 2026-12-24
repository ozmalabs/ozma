"""Emit a disposable media egress policy fragment on stdout, offline."""

import argparse
import hashlib
import ipaddress
import json
from pathlib import Path
import re
import sys


FIXTURE_PORTS = {
    "jellyfin": 8096,
    "seerr": 5055,
    "radarr": 7878,
    "kodi": 8080,
    "home-assistant": 8123,
}
ORIGIN = re.compile(
    r"(https?)://(\[[0-9a-fA-F:]+\]|[a-zA-Z0-9.-]+):([1-9][0-9]{0,4})/?"
)
LABEL = re.compile(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?")


def _unique(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate field")
        result[key] = value
    return result


def _fields(obj, required, optional=()):
    if not isinstance(obj, dict) or not required <= obj.keys() <= required.union(optional):
        raise ValueError("unexpected endpoint schema")


def _host(raw):
    if raw.startswith("["):
        ip = ipaddress.IPv6Address(raw[1:-1])
        if ip.ipv4_mapped is not None:
            raise ValueError("mapped address")
    else:
        host = raw.lower()
        labels = host.split(".")
        if len(host) > 253 or not all(LABEL.fullmatch(label) for label in labels):
            raise ValueError("invalid DNS name")
        # A numeric final label can trigger legacy octal, hex or abbreviated
        # IPv4 parsing in URL clients. Accept only canonical dotted decimal.
        if not re.fullmatch(r"[0-9]+|0x[0-9a-f]*", labels[-1]):
            return host
        ip = ipaddress.IPv4Address(host)
        if host.startswith("0.") or str(ip) != host:
            raise ValueError("unsafe IPv4 address")
    if ip.is_unspecified or ip.is_multicast or ip.is_link_local or (ip.is_reserved and not ip.is_loopback):
        raise ValueError("unsafe address")
    # ozma-capability::naming::valid_egress_host requires IPv6 brackets.
    return f"[{ip}]" if ip.version == 6 else str(ip)


def _destination(origin):
    match = ORIGIN.fullmatch(origin) if isinstance(origin, str) else None
    if not match:
        raise ValueError("expected an explicit HTTP(S) origin and port")
    protocol, raw, port = match.groups()
    host = _host(raw)
    if int(port) > 65535:
        raise ValueError("invalid port")
    if protocol == "http" and host not in {"localhost", "127.0.0.1", "[::1]"}:
        raise ValueError("provider requires HTTPS off loopback")
    return {"protocol": protocol, "host": host, "port": int(port)}


def compile_policy(text):
    config = json.loads(text, object_pairs_hook=_unique)
    _fields(config, {"OZMA_JELLYFIN_URL", "OZMA_KODI_URL", "OZMA_HA_URL", "seerr"},
            {"OZMA_MEDIA_SEERR_ORIGIN"})
    voice = config["seerr"]
    _fields(voice, {"origin", "radarr_origin"})
    origins = {
        "jellyfin": config["OZMA_JELLYFIN_URL"],
        "kodi": config["OZMA_KODI_URL"],
        "home-assistant": config["OZMA_HA_URL"],
        "seerr": voice["origin"],
        "radarr": voice["radarr_origin"],
    }
    profiles = {f"media-{service}": [_destination(origin)]
                for service, origin in origins.items()}
    if "OZMA_MEDIA_SEERR_ORIGIN" in config:
        discovery = _destination(config["OZMA_MEDIA_SEERR_ORIGIN"])
        if profiles["media-seerr"] != [discovery]:
            raise ValueError("conflicting Seerr origins")
    return {"egress_profiles": profiles}


def synthetic_policy():
    # Reproduce the handoff's admission-only HTTP fixtures. No input can
    # select a different destination under this exception to provider rules.
    return {"egress_profiles": {
        f"media-{service}": [{"protocol": "http", "host": f"{service}.invalid", "port": port}]
        for service, port in FIXTURE_PORTS.items()
    }}


def candidate_policy(path, config):
    """Project only the two reviewed grants onto the pinned candidate bytes."""
    if __package__:
        from .review_media_inventory import CANDIDATE_POLICY
    else:
        # The admission harness runs with Python isolated mode (-I).
        sys.path.insert(0, str(Path(__file__).resolve().parent))
        from review_media_inventory import CANDIDATE_POLICY

    if path.is_symlink() or not path.is_file():
        raise ValueError("expected a regular candidate policy")
    raw = path.read_bytes()
    if hashlib.sha256(raw).hexdigest() != CANDIDATE_POLICY:
        raise ValueError("unreviewed candidate policy")
    policy = json.loads(raw, object_pairs_hook=_unique)
    ticket = ["media.offers.offer_id.content-ticket.read"]
    if ("egress_profiles" in policy or "set_cookie_names" in policy
            or policy.get("set_cookie") != {"media": ticket}
            or policy.get("set_cookie_insecure") != {"media": ticket}):
        raise ValueError("unexpected existing grants")
    policy.update(compile_policy(config))
    policy["set_cookie_names"] = {"media": ["ozma_media_content"]}
    return policy


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--config", type=Path, action="append", help="endpoint-only JSON file")
    source.add_argument("--synthetic", action="store_true", help="fixed .invalid Host fixtures")
    parser.add_argument("--candidate-policy", type=Path, action="append",
                        help="with --config, emit a complete provisional policy from the pinned input")
    args = parser.parse_args()
    if args.synthetic:
        if args.candidate_policy:
            parser.error("--candidate-policy requires --config")
        policy = synthetic_policy()
    else:
        try:
            path, = args.config
            config = path.read_text(encoding="utf-8")
            if args.candidate_policy:
                candidate, = args.candidate_policy
                policy = candidate_policy(candidate, config)
            else:
                policy = compile_policy(config)
        except (OSError, ValueError, RecursionError):
            # JSON and address parser errors may include rejected credentials.
            print("Invalid endpoint configuration or candidate policy.", file=sys.stderr)
            return 2
    print(json.dumps(policy, sort_keys=True, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
