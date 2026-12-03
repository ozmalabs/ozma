# N1 contract extension: RouterOS fixture boundary

The shared N1 fixture set includes `routeros-bridge-vlan-offload` to make the
N2-M import boundary explicit. Raw provider input keeps bridge, bridge-port,
bridge-VLAN and route observations in provider form. The normalized observation
must keep configured and operational hardware offload separate; neither may be
inferred from the other. Missing operational state is partial evidence with a
residual, not a default `false` or complete observation. The fixture is
synthetic and does not identify or qualify a RouterOS release or device.

N2-M may implement this fixture mapping and offline lowering only. It must not
claim live RouterOS support or write authority.
