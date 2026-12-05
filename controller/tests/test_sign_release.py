import base64

import pytest

from controller.scripts.sign_release import _ed25519_private_bytes


@pytest.mark.parametrize("key", [
    b"\r" + bytes(range(1, 64)),
    bytes(range(63)) + b"\t",
    b"\r" + bytes(range(1, 63)) + b" ",
])
def test_raw_ed25519_private_key_preserves_whitespace_octets(key):
    assert len(key) == 64
    assert _ed25519_private_bytes(key) == key


def test_base64_ed25519_private_key_still_decodes_with_surrounding_whitespace():
    key = bytes(range(64))
    material = b" \n" + base64.b64encode(key) + b"\t\r\n"

    assert _ed25519_private_bytes(material) == key
