# Provisional B1: isolated media admission

Approval remains deferred. This check reads the isolated review tree and stops
at `Host::admit` on fresh, empty in-memory hosts with `NoCoreService`. It never
registers, attaches, activates or launches a worker. It does not establish
coexistence with other loaded capabilities, runtime parity or cutover readiness.

Run `make media-candidate-test` for a fresh capture, inventory verification
and all four admission tests. To reuse a verified pair instead, from the
workspace root point `OZMA_MEDIA_REVIEW_DIR` at the directory that
contains `candidate/` (the observed run used the path below):

```sh
OZMA_MEDIA_REVIEW_DIR=/tmp/opencode/ozma-media-review.1FFgZfA8 CARGO_BUILD_JOBS=2 \
  cargo test --locked --offline -p ozma-controller --test media_candidate_admission \
  isolated_media_candidates -- --ignored --exact --nocapture
```

Use `-- --include-ignored --nocapture` in place of the last line to include
both proposed-policy tests and the synthetic regression. Ordinary test runs
exercise the synthetic case only. `make media-admission-test OZMA_MEDIA_REVIEW_DIR="$OUT"`
checks the inventory and pinned policy first, then runs all four tests.
The isolated test asserts the observed outcomes, including known gaps. A change
to those outcomes requires review, even if it resolves a gap.

## Observed inputs and outcomes

The test reads `media/manifest.json` and `local-policy.json` under both
`candidate/capabilities/` and `candidate/opt-in/capabilities/`. It uses strict
JSON parsing and the standard policy parser. Each unsigned document receives
an in-memory signature envelope and a fresh disposable ML-DSA-65 key. The test
verifies the signature and checks that the entire raw manifest is unchanged.
No unsupported field required removal.

| Variant | Routes | Manifest SHA-256 |
| --- | ---: | --- |
| Default | 133 | `7bcbdcbcd7dc6c96bf34acae8aa8e54549bd9dfacefc909e1e905400fd9d987e` |
| Receiver | 136 | `c9cb3b49d8bd82613fe5de99d5d09854fdb0d83d80e0055d85816a6abd26bffa` |

Both policies had SHA-256 `4466bdf758d0abfc92f819382cc563f3a957067ede6c6c99775ea82555a14784`.
These hashes identify the observed files; the test checks behavior and route
counts. Receiver adds `media.receiver.read`, `media.receiver.control.write`
and `media.receiver.play.write`. Both policies list 74 credential routes and
16 unauthenticated write routes. Both variants yield the same results:

| Descriptor and policy | Result |
| --- | --- |
| `legacy::media_abi16_descriptor()` + generated policy | Direct route-policy check and host admission pass. |
| `legacy::core_descriptor()` + generated policy | `media: contract ABI 1.6 is not served by core 1.5` |
| `legacy::media_abi16_descriptor()` + `legacy::route_policy()` | Direct check and admission reject: `media: unauthenticated route branding.configuration.public is not allowed by local policy` |

## Further deployment gaps

- The generated policy omits `egress_profiles`. Admission skips profile
  resolution in this case. Direct `resolve_egress` calls fail for all five
  named profiles: `media-home-assistant`, `media-jellyfin`, `media-kodi`,
  `media-radarr` and `media-seerr`. Deployment destinations remain unresolved.
- The generated policy lists `media.offers.offer_id.content-ticket.read` in
  `set_cookie` but lacks `set_cookie_names.media`. The edge drops a TLS
  `Set-Cookie` fixture for `ozma_media_content`.

## Separate in-memory policy experiments

Both experiments run against both variants. Admission also checks the two
proposals together in memory. For explicit HTTPS origins it consumes the
complete policy from `prepare_media_egress.py --candidate-policy` and
checks that every other field is preserved. `isolated_media_candidates` continues to use
the unmodified policies.

`proposed_media_ticket_cookie_policy` adds only
`set_cookie_names: {"media": ["ozma_media_content"]}`. The existing ticket
route and `set_cookie_insecure` listings remain unchanged. The real
`edge_response_headers_for_request_at` filter preserves the controller-style 300-second,
HttpOnly, SameSite=strict fixture on TLS with Secure and on plain HTTP without
Secure. The original policy drops both. The test covers `offer-42` and the
encoded path `/api/v1/media/offers/film%3A42%20%2B%20caf%C3%A9/content`
for `film:42 + café`. It checks rejection of another name, the content route
as setter, Domain, missing HttpOnly, SameSite=None and missing Secure on TLS.
The [request-bound filter](cookie-scope.md) rejects `Path=/`, a sibling
offer, duplicate paths and tickets without the original request binding.
This test covers response filtering only;
browser delivery, request forwarding and ticket redemption remain unverified.

`proposed_media_egress_profiles` runs the [offline compiler](egress.md)
on fixed HTTP fixtures and explicit HTTPS configuration, then checks both
results against the intended host, protocol and port. It supplies one destination per
profile: `jellyfin.invalid:8096`, `seerr.invalid:5055`, `radarr.invalid:7878`,
`kodi.invalid:8080` and `home-assistant.invalid:8123`. With all five present,
ABI 1.6 admission passes and each lease resolves to exactly its own destination.
With the map present, omitting **any one** profile denies admission and names
the missing profile and lease (twenty negative cases across the two variants and two transports).
With the map absent, admission skips that check as described above. These
ports are test choices. No DNS or network calls are made, and real destinations
and transport settings still require deployment review.

Production policy, descriptor selection, contract artifacts and approvals remain
unchanged. The disposable signature provides no release authorization.
