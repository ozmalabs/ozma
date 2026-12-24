# Media content cookie containment

The Rust Host checks the admitted `media` capability and resolved route
`media.offers.offer_id.content-ticket.read`. Before sending the request to
the worker it derives the allowed cookie path from the original raw
`POST /api/v1/media/offers/{offer_id}/content-ticket` request by removing
`-ticket`. The query, worker headers and response body cannot select an offer.
The pathless response helpers drop media cookies. For policy fixtures use
`host::edge_response_headers_for_request_at` with the original method and path.

The offer must be one canonical UTF-8 segment as emitted by Python
`quote(offer_id, safe='')`: literal unreserved bytes and uppercase percent
escapes for other bytes. The Host also rejects dot segments, controls,
encoded slashes, backslashes and percent signs (including nested escapes).
The content path is limited to 1024 bytes because clients can ignore an
oversized Path and fall back to the ticket's parent directory.

Local `set_cookie` and `set_cookie_names` grants remain mandatory. This
change leaves generated policy and defaults untouched. Even with broader
grants, media can return only one `Set-Cookie`, named `ozma_media_content`,
with exactly the derived `Path`, `HttpOnly`, `SameSite=Strict` and `Secure`.
Only plain HTTP with the route explicitly listed in `set_cookie_insecure`
may omit `Secure`. The only optional extra attribute is an integer `Max-Age`,
matching the current issuer. `Max-Age=0` keeps every check. `Domain`,
`Expires`, duplicate attributes, combined cookies and unknown extensions
fail closed. Upgrades cannot issue cookies. Other capabilities retain the
existing revision 5 rules and the legacy bridge retains its pass-through.

Cookie Path follows browser prefix matching, so descendants of the content
path can also receive the cookie. Delivery still needs to validate the
ticket's audience, offer, viewer and expiry. This filter does not enable
credential forwarding or grant access to content.

Run the signed in-process dispatch tests and regression vectors locally:

```sh
CARGO_BUILD_JOBS=2 cargo test --offline --locked -p ozma-capability \
  --test media_cookie_scope --test host_r5 --test vectors_r4 --test vectors_r5
```
