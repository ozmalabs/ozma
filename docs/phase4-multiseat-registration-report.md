# Phase 4 multiseat direct registration

`ozma-multiseat --register-url <HTTP(S) base URL>` now passes the configured
controller base URL to each planned `ozma-node` child. This supports seat-node
registration where multicast DNS does not cross the supervisor/controller
network boundary. Without the option, child arguments are unchanged and node
discovery keeps its existing behavior.

The CLI rejects non-HTTP(S) schemes, missing authorities, embedded userinfo,
whitespace, query parameters, and fragments. Authentication remains separate:
the child receives its node API token through `OZMA_API_TOKEN`, and the
controller must have the corresponding per-node token or configured fallback.
The URL is not treated as a token carrier.

Verification:

- Planner test confirms the URL appears in each generated child argv.
- CLI test accepts an HTTPS base and rejects unsafe or malformed forms.
- `cargo test -p ozma-multiseat --offline` passed; `cargo check
  -p ozma-multiseat --all-targets --offline` passed.
- No live controller registration or multi-node host run was performed.
