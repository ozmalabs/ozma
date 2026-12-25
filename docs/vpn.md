# Mesh routing and proposed VPN exits

## Current Android boundary

The [Android tunnel configuration](../android/app/src/main/kotlin/labs/ozma/android/vpn/OzmaVpnManager.kt)
defaults to four mesh prefixes (`10.200.0.0/16` through `10.203.0.0/16`)
and an empty DNS server list. Inspect the actual peer configuration, OS routes
and resolver before relying on coverage. A working mesh connection alone
does not route general browsing, protect every DNS query or block traffic
after disconnect. Connect device enrollment has its own route constraints.

## Threat model

Only traffic routed into the tunnel is encrypted between the device and the
endpoint. The local network can still observe the endpoint and timing. Sites
see the exit address for forwarded traffic. Continue to use HTTPS: the exit
can inspect plaintext. Cookies, logins, fingerprinting, timing correlation
and compromised applications can still identify a user or expose data.
Operating the exit yourself gives you control over its configuration. Check
system, resolver, upstream and application logs before making privacy claims.

## Exit designs to qualify

These are requirements and scenarios. No exit service, subscription, region,
logging commitment or client control is offered by this document.

| Design | Use case | Required review |
|---|---|---|
| Tier 1: self-hosted controller | Reach home resources or browse through the home connection on public Wi-Fi | Verify reachability directly or via a relay, forwarding, operator access and exposure to the home ISP. |
| Tier 2: Connect exit | Regional egress when the controller is offline | The exit terminates the tunnel. Assess metadata retention, payload logging, capacity, fair use and costs separately from mesh relay operation. |
| Tier 3: partner exit | Choose another region | Review provider audits, jurisdiction, disclosure, logging, relay visibility and regional costs before selection. |

Compare the operator, legal obligations, setup, pricing and actual coverage
against commercial alternatives. A relay forwarding encrypted packets has a
different trust boundary from an internet exit. Neither guarantees anonymity.

## Routing and failure tests for future exits

Test mesh-only, custom per-app or destination routes, and full tunnel with
mesh services kept on their own routes. Verify app exclusions, including
Android Auto and CarPlay where applicable. Exercise both IP families.
For split DNS, check managed domains and the device default separately.
For full tunnel, require resolution through the exit and test the configured
encrypted resolver (DoH or DoT) and fallback paths.

The [controller API](../controller/api.py) exposes `GET /api/v1/dns/integrity`.
Check what each node and dashboard reports independently. For the proposed
startup and five-minute checks, collect evidence for:

- **Resolver integrity:** system resolver agrees with DoH reference
- **Transparent interception:** ISP proxying port 53 is detected and flagged
- **NXDOMAIN hijacking:** ISP "search assist" redirects are detected
- **DNSSEC validation:** signed zones validate correctly; bad signatures fail
- **DNS rebinding guard:** public names that resolve to private IPs are blocked
  at the proxy layer to prevent browser-based LAN pivoting
- **Captive portal detection:** hotel/airport portal intercepts are detected
- **DNS leak detection (full tunnel):** verifies queries route through the
  tunnel resolver rather than leaking to the local network

For a proposed opt-in kill switch, interrupt and restore the tunnel and
verify that non-tunnel traffic stays blocked, including during DNS changes.
Do not rely on that behavior until verified on the target device.
