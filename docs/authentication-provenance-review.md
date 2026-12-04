# Authentication, context, and permission provenance

**Status: architecture review and proposed SDK contract.** Preserve existing
policy outcomes during adoption. The purpose is to make evidence and decisions
explicit across systems, without silently making an existing process more or
less permissive. A change to an access policy is a separate, reviewable change.

## What Ozma knows and what it decides

Ozma connects five distinct questions: **who or what was authenticated, what
context was observed, what authority was delegated, what the resource owner
allowed, and what actually happened.** A single `authenticated` flag, a scalar
trust score, or a label such as `biometric` cannot answer those questions. The
same evidence can support different decisions at different endpoints because
their policies differ, while retaining the original provenance.

| Record | Meaning |
|---|---|
| Authentication event | A verifier's assertion about a scoped principal and credential use: issuer, subject, event and verification times, method, issuer-defined assurance profile, audience and any session, request or key binding. Distinguish authentication time from token issuance, refresh and evaluation. |
| Request context | Time-bounded observations about the requesting device, software/posture, local or remote session, originating process or workload when available, delegation chain, channel and target. Each fact has its own source, scope, coverage, age and trust assessment. |
| Grant or consent | Delegated actions, resources, audience, purpose where constrained, validity and revocation, with issuer and grant lineage. Consent at the target is independent of credential strength. |
| Admission decision | The resource owner's effective permission aperture for the operation, with decision ID, policy revision, evidence references, timing and limiting frames. Include the reason for allowance, denial, step-up, local confirmation, or unresolved evidence where those dispositions exist in policy. |
| Effect and audit | Application/readback and effects remain separate from admission. Store attributable security events and authorized, redacted views in the mesh observation model. |

### Confidence is scoped to a claim

For each material fact distinguish validation (e.g. issuer signature checked),
source authority, binding to this request, freshness, and observation coverage.
Use qualitative states such as verified within scope, issuer-asserted,
inferred, stale, conflicting, unavailable, or withheld as appropriate;
these are dimensions and reasons, not a universal ranking. Include quantitative
confidence only when the verifier supplies its meaning and calibration. A
biometric similarity score is neither the probability that this request came
from the user nor interchangeable with a score from a different sensor.

Authentication assurance, identity proofing, federation assurance and device
posture are independent. Preserve the issuer's semantics before mapping any
levels. A platform assertion of user verification is not necessarily evidence
that biometrics specifically were used. A device certificate establishes its
bound identity, not compliance with a device standard; a time-bounded posture
result must name the verifier and standards/profile it evaluated. Revocation or
expiry can make evidence inadmissible now without erasing its original result.

### Example: biometric auth, trusted device, remote session

Suppose an issuer reports biometric authentication of a user at time X. A
device verifier separately attests that the requesting host met a named
baseline at time Y. A session observer reports a remote session attached to
the same OS user session when the request arrived. Retain all three facts and
their join evidence. The biometric event remains valid evidence of what
happened at X; it does not prove physical presence for the later request. The
remote session is relevant context; it does not by itself prove the request
came from the remote operator. Distinguish `remote session present` from
`request attributed to remote input`, and `not observed` from a qualified
observation of absence. An observer that only covers one seat cannot assert
that no other session exists. Do not join sessions just by username or address.

A policy can accept the original flow, allow a narrower permission, or
require fresh verification or local consent if that is what the endpoint
already requires or explicitly chooses. If policy requires locality and it
cannot be established, return the corresponding residual. Do not treat a
missing new context field as a policy change when projecting an existing
decision. Recheck relevant context at the actual enforcement point or within
its declared validity window; a prior receipt is not a permanent grant.

### Evaluate the action in context

An authentication event does not approve a session's entire menu of actions.
Evaluate the requested operation and resource against its owner's policy and
the context valid at that point. A policy can require combinations or
alternatives of evidence: for example, a verified scoped service grant, or a
recent user authentication plus local consent. Represent the required scope,
maximum evidence age, observer coverage, request/session binding and any
continuing conditions explicitly. Step-up supplies missing evidence for the
specified action or scope; it does not lift an unrelated restriction.

| Illustrative request | Possible policy result using the same underlying session |
|---|---|
| View routine device status | Allow the scoped read; no additional user interaction. |
| Start remote control | Offer view-only if the applicable intent and policy permit that narrower result; request target-local consent before enabling input. |
| Change settings under a remote session | Allow a narrow change under a standing grant, or ask for fresh verification if that operation requires it. A remote session being present is distinct from the request originating there. |
| Publish a credential or transfer trust ownership | Require the applicable operation-specific evidence or approval; leave the action pending or deny it when it is outside the allowed aperture. |

These are examples, not mandated policies. A decision can allow the requested
action, allow a stated subset, offer a conditional or pending result with
named recourse, or deny. Pending evidence grants no execution authority.
Where an operation requires continued context, bound the grant and specify
what happens when the context changes, expires or becomes unobservable, such
as pausing control while preserving authorized viewing. An issued decision
and a later reevaluation have separate receipts.

For a composite intent, evaluate permissions on each effect and its targets,
not only on the initial request. Report partial or pending authorization
explicitly. If the user required the effects together, do not run a subset
merely because some steps are individually allowed. Recheck scheduled effects
against the policy and evidence required at execution; the automation's
installation receipt is not a fresh authentication event for a future trigger.

## Current implementation review

These are source observations from the runtime checkout, not interoperability
or live security qualification.

| Surface | Existing behavior and evidence gap |
|---|---|
| [Controller REST middleware](../controller/api.py) and [JWT helper](../controller/auth.py) | `AuthContext` carries an authenticated flag, method, scopes, address and optional user ID. The middleware can populate authenticated/all-scope contexts for disabled auth, exempt routes and configured WireGuard-subnet bypass. Preserve these as different **admission bases**, not as verified end-user identities. A subnet match is not request-bound device attestation. The generic JWT verification call in this middleware does not pass expected issuer or audience; the helper supports them when called with expectations. `iat` is issuance time, not user authentication time. |
| [Native grants](../ozma-auth/src/grant.rs), [session claims](../ozma-auth/src/token.rs), [session lifecycle](../ozma-session/src/lib.rs) | Grants, scoped session claims and target consent already separate different decisions. The claims carry client, session, optional node, issue/expiry, permissions and a nonce; they do not say how a human authenticated or which input session originated a request. The in-memory `GrantStore` is not a durable infrastructure authority ledger. |
| [Mesh CA](../ozma-mesh/src/mesh_ca.rs) and [C6 offline evidence](core-c6-offline.md) | Mesh credentials and reachability are independent of application admission. The C6 fixture's retained node API bearer is node-wide; its session consent and scoped offers do not prove per-peer persistent admission, offline revocation or human presence. |
| [Controller IdP](../controller/idp.py) | The code describes an OIDC-compatible provider and session integration, but its token endpoint marks authorization-code flow as TODO in this checkout. Treat general relying-party SSO interoperability as a qualification item, not a current capability established by discovery endpoints. |
| [Routing security draft](routing/security.md), [Aperture policy](aperture-policy.md), and [dimension implementation](../ozma-aperture/src/dimension.rs) | The current `auth_strength` dimension orders method labels including `local`. It can remain a legacy policy vocabulary during migration; do not export that ordering as a confidence or assurance scale. Adopt named evidence predicates for new contracts while keeping chosen/forced/negotiated authority and policy receipts. The reviewed paths do not establish runtime evaluation of remote-session context. |

## Security as intent

**Security outcomes are first-class intents.** An authorized owner can say
what must be true without specifying a firewall, identity provider, device
setting, or enforcement path. Examples include “guests can use the living-room
lights but cannot change their configuration,” “only local users can approve
control of this workstation,” and “keep the management network unreachable
from guest devices.” An intent can also pin a mechanism, evidence method, or
approval procedure when that detail is part of the requirement.

Express the invariant over scoped principals or roles, resources, actions,
context, and time. For example, “approval must originate from the workstation's
local seat” is an attribution requirement; the existence of some remote
session is only one input to evaluating it. Temporary guest access and
standing isolation use the same temporal intent model, with explicit expiry,
revocation and continuation semantics. Separate a request to perform a
protected action from a request to change who is allowed to perform it.

Resolve a security intent to candidate enforcement and evidence across systems.
For guest isolation that might include endpoint grants, network policy and
identity bindings. Record what each provider can enforce, what it can verify,
and who owns the change. The [Infrastructure IR](infrastructure-graph-ir-proposal.md)
then tracks the approved plan, controls accepted at application time, and
whether current evidence supports the same invariant. A new topology can
require a different enforcement plan without changing the security intent.
An unsupported control or insufficient evidence produces a residual; a plan
does not substitute a weaker control unless it meets the stated requirement.

**A security intent is not a grant.** Only authorized owners can install or
change access policy, and the action of installing it is itself admitted under
existing authority. An intent cannot approve itself, grant its author new
authority, or override a forced protection. Ordinary action resolution consumes
the effective admitted policy; it cannot rewrite that policy to succeed.
Existing processes retain their decisions unless an authorized policy change
explicitly changes them.

### Physical access and actuation

The same lifecycle covers locks, vehicles, gates and other physical endpoints.
For example, “let the contractor unlock the side door from 9 to 11,” or “let
this driver unlock the vehicle but keep driving authority separate,” describes
an access outcome. A provider can realize it through a scoped credential, a
local controller or another qualified mechanism. Vehicle entry, start, and
movement are separately scoped capabilities; a credential for one does not
establish the others. Time, proximity, local presence, and any physical
preconditions are evidence claims with their own source and freshness.

The endpoint's own safety and access controls remain part of admission. A
physical override, independent remote, offline lock, or vehicle-side policy
may change what can be enforced or observed; record that limitation rather
than claim exclusive control. Distinguish command acceptance, reported latch
or vehicle state, and independent evidence of the physical outcome. A grant
expiry stops future authorized use under the applicable policy; it does not
prove the door relocked or imply that Ozma should change a moving vehicle's
state. Any follow-up effect needs its own intent, context and authority.

Add a deterministic fixture in which the same security intent is realized by
two graph bindings. Preserve the intent and requirement IDs, compare the
application and current assessments, and return `unknown` on missing coverage.
Reject a proposal that widens authority or applies a newly authored permission
before policy admission. For a cross-domain cutover, verify required isolation
through intermediate states as well as in the resulting graph.
For physical access, use lock and vehicle provider doubles to check separate
effect scopes, expiry while offline, independent manual changes, and that an
acknowledged unlock is not automatically reported as a verified latch state.

## Interop without upgrading a claim in translation

Make a portable auth evidence and decision envelope in the SDK. Each adapter
declares which claims it can import or export, trust anchors and validation,
identity and session mappings, and mapping fidelity. Keep source revisions and
digest/restricted references for evidence that cannot be embedded. Validate
issuer, audience, intended use and channel or key bindings as applicable.
Forward only the allowed projection. Preserve the original issuer and actor
chain; a bridge can attest what it verified, not facts it never observed.
Where an endpoint cannot represent a required distinction, report unsupported
or refuse that translation as policy requires. Do not turn an MQTT broker
identity, proxy address, shared service account, or TLS tunnel into a human
authentication claim. Keep authorization at the relevant enforcement point.

| Precedent | What to reuse |
|---|---|
| [NIST SP 800-63-4](https://pages.nist.gov/800-63-4/) | Separate identity, authentication and federation assurance. Reuse profiles explicitly supported by an issuer and accepted by a relying party, not a global confidence score. |
| [OpenID Connect Core](https://openid.net/specs/openid-connect-core-1_0.html), [AMR values, RFC 8176](https://www.rfc-editor.org/rfc/rfc8176.html), and [WebAuthn](https://www.w3.org/TR/webauthn-3/) | Preserve `auth_time`, `acr`, `amr`, and verification semantics without inferring a method from a generic verification flag or a new token timestamp. Use federation connectors for SSO where qualified. |
| [RATS, RFC 9334](https://www.rfc-editor.org/rfc/rfc9334.html) and [SPIFFE](https://spiffe.io/docs/latest/spiffe-about/spiffe-concepts/) | Separate evidence, verifier appraisal and relying-party policy; distinguish workload identity and trust domain from the human user or current device posture. |
| [OAuth Token Exchange, RFC 8693](https://www.rfc-editor.org/rfc/rfc8693.html) | Preserve subject and actor/delegation distinctions, issuing only credentials appropriate to the recipient and scope. An actor chain supplies context, not automatic permission propagation. |
| [OpenID CAEP](https://openid.net/specs/openid-caep-1_0-final.html) and [OCSF](https://schema.ocsf.io/) | Exchange context changes or revocation signals and translate audit events for SIEM consumers. Validate event origin and handle gaps; ingest and log correlation do not authorize requests. |

This lets Ozma act as a **trust and policy integration platform**, provide SSO
through qualified federation, and support SIEM collection, correlation and
export using the same facts. Those are roles, not claims that every node ships
an identity provider, policy engine, or full SIEM. Keep raw biometric data,
tokens, secrets and unnecessary session detail out of general graph and log
views. Disclosure, retention and evidence access have their own apertures.

## Migration and deterministic tests

1. Inventory decisions by entry point, including controller REST, WebSocket,
   node/session admission, mesh, proxy/federation and ingress bridges. Capture
   baseline input, policy, result and available evidence. Mark gaps rather
   than fabricate identity or context for a legacy route.
2. Add evidence and decision projections in observation mode. Compare
   baseline and proposed dispositions with the same policy and fixed inputs;
   label any difference and make policy migration opt-in. For stable SDK
   semantics, separate envelope validation from policy choices.
3. Use synthetic issuer, device and session facts, fixed times and explicit
   policy fixtures. Verify that biometric age and token age differ; a device
   can be trusted while remote-session attribution is unknown; a new context
   fact can change one declared policy's decision and leave another unchanged;
   legacy exemption or subnet bypass never exports human identity or stronger
   scopes. Exercise conflicting and withheld context, expiry/revocation,
   wrong audience, delegation, and lossy translation. Compare deterministic
   receipts and ensure no secrets reach the reporting projection.
