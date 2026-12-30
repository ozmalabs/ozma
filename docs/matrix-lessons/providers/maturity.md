# How to advance a provider proposal

Record the stage, proposer, use case, exact dependencies, affected callers,
authority and data boundaries, compatibility plan, open objections and links to evidence
in the proposing PR. These stages describe local evidence only.

| Stage | Evidence needed to enter |
| --- | --- |
| Proposed | Show a concrete exchange, failure case and why existing operations or profiles do or don't suffice. Identify who can observe or cause each effect. |
| Implemented | Link runnable code, pinned contracts, positive and rejection vectors, limitations and a maintainer. |
| Interoperable for a named slice | An independent consumer runs against the producer. Publish commands, revisions, observed results and untested boundaries. Recheck on contract or behavior changes. |
| Retired | Record the last working revision, reason, replacement or removal path and migration window. Keep old evidence accessible. |

Reviewers should withhold advancement on unresolved authority, compatibility or evidence gaps.
If reproduction breaks, narrow the claim to the last demonstrated stage. The
[coverage example](../../../examples/provider-interop/) demonstrates the third stage
for a local fixture exchange only. Two languages here do not establish independent adoption.

## Where decisions belong

Runtime adapters and deployment policy stay here. Take new shared contracts to the MIT
SDK first, one logical change per PR. Include golden vectors, migration notes where
applicable and regenerated bindings. Keep the dependency one-way; SDK tools and tests
must run without this runtime. Follow [SDK governance](../../../sdk/GOVERNANCE.md)
for conformance, semantic release tags, qualification notes and a reviewed submodule bump.

Only the SDK registry assigns `draft`, `stable` or `deprecated`. Neither implementation
count nor a passing example changes that status. Stable schema IDs gain optional fields
only; breaking changes need a new `/N`. For protobuf keep `ozma.v1`, reserve removed
field numbers and check `buf breaking` against the previous release tag.
