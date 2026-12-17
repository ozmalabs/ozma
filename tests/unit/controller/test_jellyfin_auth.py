import pytest

from controller.jellyfin_auth import jellyfin_authorization_header


def test_jellyfin_authorization_has_required_client_metadata_and_token():
    assert jellyfin_authorization_header("fixture") == (
        'MediaBrowser Client="Ozma", Device="Ozma Controller", '
        'DeviceId="ozma-controller", Version="1.0.0", Token="fixture"'
    )


def test_jellyfin_login_authorization_omits_token_but_keeps_client_metadata():
    assert jellyfin_authorization_header() == (
        'MediaBrowser Client="Ozma", Device="Ozma Controller", '
        'DeviceId="ozma-controller", Version="1.0.0"'
    )


@pytest.mark.parametrize("token", ["", "bad\rvalue", "bad\nvalue"])
def test_jellyfin_authorization_rejects_empty_and_header_injection(token):
    with pytest.raises(ValueError, match="token is invalid"):
        jellyfin_authorization_header(token)
