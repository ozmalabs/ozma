# Experimental two-provider flow vector

[`n3-flow-vector.json`](../controller/network_ir/fixtures/n3-flow-vector.json)
is a language-neutral JSON conformance vector exercised by the controller. It
is authored synthetic data and has no vendor model, firmware or API revision
applicability. The SDK integration draft extracts the scoped finding from this
vector as `org.ozma.network-flow-evidence/1`. The replay format remains an
experimental fixture and does not establish a NetworkDeviceSpec catalog entry.

## Exercised encoding

| Field | Meaning |
|---|---|
| `version` | `network-flow-fixture-experimental-1`; identifies this replay format only. |
| `providers` | Linux and RouterOS records with independent `scope`, native-shaped `raw` inventory, and `attachments` from segment IDs to imported interface resource IDs. An attachment must resolve in the same scope. |
| `selectors` | Operation-keyed, directional IPv4 selectors with `source` and `destination` segment IDs. Optional `transport` is `tcp` or `udp`; optional integer `destination_port` (1–65535) requires a transport. Omission leaves that dimension unconstrained within IPv4. |
| `paths` / `enforcement_point` | One declared fixture path per operation, represented as `[source, "fixture:forward", destination]`. The vector asserts that these flows traverse this point in its synthetic topology. Inventory supplies attachment identity; it does not establish routing, the absence of bypass paths, or enforcement. |
| `policy` | Synthetic `rules` in first-match array order and an explicit `default`. Rule selectors use the same shape as the queries; verdicts are `permitted` or `denied`. A rule that only overlaps a portion of the requested selector yields indeterminate if reached. Unsupported rule semantics also yield indeterminate. |
| `expected` | Shared result assertions for both providers; test data, never an input verdict. |

Replay through the normal controller startup by setting
`OZMA_NETWORK_IR_FIXTURES` to `controller/network_ir/fixtures`. The read-only
explain route, `/api/v1/network/inventory/{scope}/explain?operation=…`, accepts
`fixture:n3:linux` or `fixture:n3:routeros` and these two operations:

- `display-flow`: viewer-to-display IPv4 UDP/443 is inferred `permitted` by
  the first rule, before the broader display deny.
- `management-isolation`: viewer-to-management IPv4 traffic is inferred
  `denied` by the fixture default. This is a directional selector, not a claim
  about IPv6, other sources, return traffic or a deployed management network.

Run the replay and evidence-gap checks without any provider access:

```sh
python3 -m pytest tests/unit/controller/test_network_ir_api.py -q -p no:cacheprovider
```

The result's operation `status` remains `exact` or `indeterminate` for this
slice. `finding` separately encodes `verdict`, `coverage`, `basis`,
`enforcement_point` and `policy_decision` (`default` or `rule:<zero-based index>`).
`exact` and `complete` describe an inference within this
vector, with `basis: "synthetic-inference"`. `partial` accompanies an
`indeterminate` verdict for incomplete, stale, failed-refresh or critical
evidence; `unknown` covers absent, unavailable or mismatched evidence. An
indeterminate finding has no enforcement point and includes a residual.
Inventory results for these scopes carry `synthetic_replay: true`; their
`observed_at` is the replay timestamp and expires under the importer's normal
freshness window. A successful replacement clears the old flow binding.

This exercises native-shaped Linux link and RouterOS bridge/port/VLAN imports
plus one shared evaluator. It does not translate native routes, VLAN forwarding,
or firewall rules, lower policy, or measure packet delivery. Live qualification
still needs per-operation, named Linux and RouterOS observations tied to the
same selectors, current path/enforcement evidence and independent forwarding
evidence, with negative results bounded to the actually exercised coverage.
Stable publication also needs scope- and revision-qualified device applicability
and a reviewed Resource Graph binding.

The [Linux namespace lab](network-linux-flow-lab-evidence.md) separately
records direct packet evidence for a narrower pair of IPv4 UDP/443 selectors.
That evidence is not an input to this replay encoding.
