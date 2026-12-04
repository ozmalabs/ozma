#!/usr/bin/env python3
"""Check the v1 update canonicalization vector using Python's stdlib only."""

import json
from pathlib import Path


FIXTURE = (
    Path(__file__).resolve().parents[1]
    / "docs/fixtures/device-update-v1/canonical-payload.json"
)
PAYLOAD_FIELDS = {
    "contract_version",
    "release_id",
    "operation",
    "flash_method_id",
    "artifact_type",
    "target_id",
    "compatible_hardware",
    "artifact_size",
    "sha256",
    "expires_at",
    "required_permission",
    "runtime_abi",
    "capabilities",
    "resource_bindings",
}


def reject_duplicate_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key: {key}")
        result[key] = value
    return result


def reject_non_integer_numbers(value):
    if isinstance(value, dict):
        for key, child in value.items():
            if type(key) is not str:
                raise SystemExit("JSON object keys must be strings")
            reject_non_integer_numbers(child)
    elif isinstance(value, list):
        for child in value:
            reject_non_integer_numbers(child)
    elif type(value) is float:
        raise SystemExit("floating point values are outside the v1 canonical contract")


def main() -> None:
    vector = json.loads(
        FIXTURE.read_text(encoding="utf-8"), object_pairs_hook=reject_duplicate_keys
    )
    payload = vector["payload"]
    reject_non_integer_numbers(payload)
    if set(payload) != PAYLOAD_FIELDS:
        raise SystemExit("payload fields differ from the v1 contract")
    for field in ("contract_version", "artifact_size", "expires_at", "runtime_abi"):
        if type(payload[field]) is not int:
            raise SystemExit(f"{field} must be an integer (booleans are not accepted)")
    for field in ("compatible_hardware", "capabilities", "resource_bindings"):
        values = payload[field]
        if not isinstance(values, list) or not all(type(value) is str for value in values):
            raise SystemExit(f"{field} must be an array of strings")
        if values != sorted(set(values)):
            raise SystemExit(f"{field} must be sorted and unique")

    # ensure_ascii=False is required to match UTF-8 strings rather than \u escapes.
    actual = json.dumps(
        payload, sort_keys=True, separators=(",", ":"), ensure_ascii=False
    ).encode("utf-8")
    expected = vector["canonical_utf8"].encode("utf-8")
    if actual != expected:
        raise SystemExit("canonical UTF-8 bytes differ from the committed vector")
    for name in ("public_key_hex", "signature_hex"):
        value = vector[name]
        if len(value) != (64 if name == "public_key_hex" else 128) or any(
            char not in "0123456789abcdef" for char in value
        ):
            raise SystemExit(f"{name} is not correctly sized lowercase hexadecimal")
    print("device update v1 canonical payload vector: OK")


if __name__ == "__main__":
    main()
