
@pytest.mark.parametrize(
    "port",
    [0, 65536, -1, True, 7380.5, None, "7380x", "", " 7380", "١٢٣"],
)
def test_discovery_rejects_invalid_api_ports(port):
    with pytest.raises(ValueError):
        discovered_controller_origin({}, "192.0.2.1", port)


def test_discovery_brackets_ipv6_legacy_origin():
    assert discovered_controller_origin({}, "2001:db8::1", 7380) == "http://[2001:db8::1]:7380"
