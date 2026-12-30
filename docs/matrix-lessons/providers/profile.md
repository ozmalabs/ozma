# Minimal provider profile: one coverage read (local draft 1)

This optional slice answers “what coverage was observed for this accepted pass?”
Both [fulfillment declaration](../../../sdk/spec/schemas/core/fulfillment-declaration-v1.schema.json)
(`org.ozma.fulfillment-declaration/1`) and [service contract](../../../sdk/spec/schemas/core/service-contract-v1.schema.json)
(`org.ozma.service-contract/1`) are SDK drafts. Use JSON Schema 2020-12. The following
requirements apply only to this profile. No new schema ID is allocated.

1. **Select.** The producer supplies one bare declaration. Validate it against the
   declaration schema (no added `schema` field). Match the local request exactly:
   `scope=home`, `subject=vacuum-1`, `provider=vacuum-1/status`, `id=coverage`,
   `revision=1` (string), `outcome=pass-coverage`, `evidence=coverage-assessment`,
   `destination=home/panel`. These are fixture identifiers. Reject missing destination,
   unknown evidence, extra fields or any mismatch; never guess from payload shape.
2. **Bind.** Resolve `operation` to the trusted [cleaning-status](../../../sdk/conformance/golden/cleaning-status-contract.json)
   contract, revision `draft-2`, name `coverage`. Require a repeat-safe read with no
   effects. Validate the contract and follow `inputFrom` to the same vacuum's
   [cleaning-job](../../../sdk/conformance/golden/cleaning-job-contract.json) `draft-1`
   `start` result. Validate that result and the opaque `passId` against the input schema.
   Never invoke or replay `start` to obtain a status answer.
3. **Admit separately.** Require prior authorization to see the offer and read the
   selected household pass. The offline example assumes visibility and models read
   permission locally. A deployment must also verify the binding, availability,
   freshness and disclosure policy before use; see [fulfillment semantics](../../../sdk/spec/prose/core/fulfillment-declaration.md).
4. **Assess.** Exchange one JSON input and one decision outcome. Require exactly
   `{"return":"complete"}`, `{"return":"partial"}`, `{"return":"unknown"}` or
   `{"fail":"unknown-pass","payload":null}` as defined by the operation decision,
   output and failure schemas. Reject malformed, ambiguous or unsupported responses.
   Only full uncontested evidence for the requested pass supports complete. Mixed
   cleaned and skipped areas support partial. Missing or conflicting evidence can
   yield unknown; an unrecognized ID is a failure. Acceptance and docking prove no coverage.

The [example](../../../examples/provider-interop/) defines local process framing.
Discovery transport, catalog publication, dispatch, authentication, writes, live
device verification and evidence attestation are outside this slice.
