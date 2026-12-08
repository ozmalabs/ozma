# Linux flow evidence: unprivileged namespace lab

**Observed 2026-12-08.** Two directed IPv4 UDP/443 cases ran on Ubuntu kernel
`6.8.0-151-generic` (`#151-Ubuntu SMP PREEMPT_DYNAMIC`, x86_64), with
util-linux `2.39.3`, iproute2 `6.1.0` (libbpf `1.3.0`), and nftables `1.0.9`.
Evidence scope: `linux:unprivileged-user-netns:ozma_flow_lab`.

## Reproduce

From the Ozma runtime repository, as an ordinary user:

```sh
python3 dev/network-lab/linux_flow_evidence.py
```

Requires Python 3, `unshare`, `ip`, `nft`, `sysctl`, and kernel support for
unprivileged user/net namespaces, veth, and nftables. The script refuses an
initial root invocation. The gateway starts in a new network namespace with
only loopback, under a single-UID user namespace; capabilities to configure
interfaces, routes, forwarding, and nftables are scoped to the lab. It uses
three separate endpoint network namespaces and three private veth pairs, with
no interface or route to the host or outside the lab. Endpoint processes and
their namespaces are released at exit. No deployed credentials are used.

The viewer (`192.0.2.2`), display (`198.51.100.2`), and management
(`203.0.113.2`) each have only lab routes via the gateway. The gateway's
`ip/ozma_flow_lab/forward` base chain has a drop default and explicit counted
accept and drop rules for the tested display and management selectors. The
script reads the nftables chain with `nft -j list chain` before and after
traffic and requires the expected counter deltas.

## Results

| Test | Receiver evidence | Enforcement evidence |
|---|---|---|
| Viewer → display `198.51.100.2:443/udp` | Received `ozma-display` from `192.0.2.2`. | Display accept counter `+1`. |
| Viewer → management `203.0.113.2:443/udp` | One datagram sent; none received in a one-second receive window. | Management drop counter `+1`. |
| Gateway → same management socket (receiver control) | Received `ozma-management-control` from `203.0.113.1`. | Local gateway traffic does not traverse the forward chain. |

Three consecutive reruns reproduced the packet results and counter deltas.
Read-only before/after checks from the launching namespace found its namespace
identity, interface identities, IPv4/IPv6 route tables, and IPv4 forwarding
setting unchanged.

This is measured delivery and a bounded non-delivery result with matching rule
evidence for two datagrams in the named Linux lab. The explicit counted drop
is a test instrument for UDP/443; it does not qualify the offline fixture's
broader IPv4 management selector, alternate paths, return traffic, or other
transports. The receiver and fixture payload are UDP test sockets, with no
application-level display session. The lab does not translate native rules
into Network IR or feed a live result into the controller. The experimental
SDK encoding continues to represent synthetic replay only. RouterOS flow
qualification and the remaining N3 publication gates are open.
