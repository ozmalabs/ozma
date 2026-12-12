# Organizations, governance, and rules in Ozma

**Status: SDK proposal.** Businesses, government bodies, and other
institutions are first-class participants in Infrastructure IR. The graph
can represent what an organization is, who can act for it, how its processes
work, which rules apply, and how a decision was made. This is a shared model
for institutional activity, with optional domain profiles; a mesh does not
need an ERP, a government registry, or a complete copy of the law to use it.

**Model institutions loosely by default.** A business can be represented by a
name, a few relationships and observations of how work gets done. Do not
require a formal organization chart, a workflow for every action, or a complete
rule inventory. Different observers can hold different, partial accounts of
the same institution; an explicit rule and an informal practice can coexist.
See the [institutional model review](institutional-model-review.md) for
rules-in-use research, process mining and the resulting conformance additions.

## Organizations and business processes

| Record | What it represents |
|---|---|
| **Organization and mandate** | A legal entity, agency, team, office or service, with scoped identity, purpose, jurisdiction where applicable, relationships and authoritative source. A legal entity, its organizational units, and its IT tenant are distinct. |
| **Role, appointment and delegation** | A role and the person, organization or service currently bound to it. Include what they may decide or do, on whose behalf, in what scope, and for how long. Keep employer, employee, contractor, regulator and service-provider relationships explicit without disclosing private Person IR profiles. |
| **Process, case and occurrence** | A versioned workflow or case definition and individual cases such as a purchase, permit or service request. Represent goals, steps, deadlines, inputs, dependencies, records, approval points and outcomes. People can perform steps or make decisions where required. |
| **Instrument, rule and obligation** | A contract, policy, law, permit condition or organizational decision, with authority, source text and version, applicability, effect time, exceptions and review procedure. A rule can govern permission, prohibition, an obligation, an eligibility decision, or a preference; those effects remain distinct. |
| **Decision and evidence** | A rule evaluation or an authorized human decision, including applicable rules, relevant facts, uncertainty, disposition and recourse. A decision is distinct from issuing notice, performing a transaction, or verifying fulfillment. |

Use [Person IR](person-ir.md) for people, the [temporal intent model](temporal-intents.md)
for workflows and obligations, and the [authentication and authority model](authentication-provenance-review.md)
for acting on behalf of another party. A standing obligation such as “renew
the permit before expiry” can create reminders and review tasks. It does not
authorize the system to submit a declaration, pay a fee or sign an agreement.
Track the state of each effect, including pending evidence or decision and the
owner responsible for it.

## Rules are attributable, scoped, and reviewable

### Stated rules, revealed practices, and emergent rules

Keep **what was stated**, **what happened**, and **what an observer infers from
it** separate. A published procedure, a trace of actual cases and an inferred
practice can all refer to the same process. Repeated behavior can reveal a
practice without establishing a formal rule, a permission, a violation, or
anyone's motivation. Record whose view it is, the cases and time window it
covers, counterexamples, and gaps. A different path may reflect an exception,
discretion, limited capacity, unavailable information or a mistaken inference.
Do not resolve that ambiguity just to produce a tidy workflow.

Rules can **emerge without formal adoption**: teams develop an informal
handoff, or people repeatedly defer to a trusted colleague. Record a candidate
or established practice at the evidence grain available; refine, split or
retire it when new cases arrive. Use it for explanation or prediction within
policy. If an owner later adopts it as a formal rule, record a separate
authorized event with its own scope and start time. Neither observation nor
repetition confers authority to enforce it.

### Enforcement and information are separate apertures

| Dimension | What the model distinguishes |
|---|---|
| **Stated strictness** | A binding requirement, a discretionary standard, a preference, or guidance; declared exceptions and recourse. Strictness can differ by action, party, place and time. |
| **Enforcement capacity** | Who may inspect or act, which cases they can reach, time and staffing limits, available tools and follow-through. A strict rule can have limited practical coverage. Capacity does not create authority. |
| **Information available to the entity** | What a decision-maker could observe or infer at the time under its disclosure and observation aperture. Facts Ozma knows now may not have been visible to the institution then. |
| **Revealed enforcement** | Observed checks, warnings, waivers, sanctions or non-action, with coverage and attribution. No check is different from checking and accepting; an unobserved check is different from both. |

For example, a published procurement rule may require two approvals. Observed
cases show one recorded approval and a later review during a staffing shortage.
Ozma can show the divergence, which cases support it and what reviewers knew
then. It cannot conclude from those traces alone that a second approval was
unnecessary, that there was no private approval, or that the next case should
bypass the rule. An authorized viewer can compare stated and revealed
processes at the permitted grain without exposing private case details or
assuming hidden facts were available to the original decision-maker.

### Binding and formalized rules

Distinguish rules that define what counts as an institutional fact (for
example, what creates a valid approval) from rules that constrain conduct
(for example, the duty to notify after approval). Keep powers to amend a rule,
grant an exception and hear a challenge separate from the power to work a case.

- **Separate source from interpretation.** Preserve authoritative text with
  citation, versions and dates. A machine-readable rule or decision table is
  a reviewed interpretation of specified clauses, with its own version,
  approver, scope and validation. An import or inferred interpretation can be
  informative until it is approved for use. Do not present it as the governing
  text or silently apply changed interpretations to old decisions.
- **Make applicability and time explicit.** A rule can depend on jurisdiction,
  site, activity, parties, role, monetary scope, process state, or event time.
  Record effective dates and applicable evidence windows. An older rule may
  govern an existing agreement even after new rules take effect. Reevaluate
  outstanding cases according to the governing transition policy; preserve
  as-of decisions and what was known at the time.
- **Resolve precedence only where declared.** An applicable law, delegated
  regulation, permit, contract, internal policy and preference may interact;
  no universal priority formula resolves every system. Encode sourced
  precedence, authorized exceptions and delegation explicitly. A preference
  can be overridden, but it cannot waive a binding rule or grant authority.
  Conflicts, missing facts and matters requiring discretion can go to the
  designated owner for clarification, decision, review or appeal. Absence of
  evidence is not proof of a breach or of eligibility.
- **Distinguish decision and execution.** Structured, adopted rules can be
  evaluated deterministically with pinned inputs. Admissibility can depend on
  a human judgment or consent; record that judgment as evidence with the
  person's authority, not as a prediction of what they would decide. Only
  authorized owners can amend binding rules or act on their results.

## Precedents to reuse

| Reference | Useful boundary |
|---|---|
| [W3C Organization Ontology](https://www.w3.org/TR/vocab-org/) | Organizations, units, memberships, roles and organizational change. Keep these separate from account and device identity. |
| [OMG BPMN](https://www.omg.org/spec/BPMN/), [CMMN](https://www.omg.org/spec/CMMN/) and [DMN](https://www.omg.org/spec/DMN/1.5/) | Distinguish predictable workflows, evidence-driven case work and decision rules. Import the supported subset with fidelity and provenance; do not require every engine to implement these languages. |
| [OASIS Akoma Ntoso](https://docs.oasis-open.org/legaldocml/akn-core/v1.0/os/part1-vocabulary/akn-core-v1.0-os-part1-vocabulary.html) and [LegalRuleML](https://docs.oasis-open.org/legalruleml/legalruleml-core-spec/v1.0/os/legalruleml-core-spec-v1.0-os.html) | Represent legislative and legal sources separately from machine-readable normative rules. Source, time, exceptions and authority matter; importing a document does not settle its application. |
| [W3C ODRL](https://www.w3.org/TR/odrl-model/) and [PROV](https://www.w3.org/TR/prov-dm/) | Preserve permissions, prohibitions, duties and provenance of decision inputs, actors and effects. An information-sharing duty cannot itself expand disclosure permission. |

## Example: a business orders a building upgrade

A facilities team wants to add a charger at a leased site. Ozma links the
business, its authorized representative, the site and electrical constraints,
the lease terms, and an applicable permitting authority. One workflow can
draft a purchase under the organization's policy, identify which evidence a
permit application needs, and track owner approval, submission and inspection.
The permit is an external decision with its own scope and conditions. A
supplier quote or a favorable technical assessment is not a permit, and an
approval to spend is not authority to modify a feeder.

Routine authorized tasks can be automatic. If the cost falls within existing
delegation and the relevant facts are present, the workflow can advance without
requiring someone to pick systems or re-enter data. If two rules conflict or
the applicant lacks authority, surface the actual decision or missing evidence.
Show a concise case status by default; an authorized reviewer can inspect the
exact rule, version, evidence and decision. Share only the necessary projection
across parties, such as the fact that someone is authorized to file, rather
than their private profile or the organization's full records.

## First deterministic conformance slice

Use fictional organizations, a fictional permit rule set and synthetic case
records. Replay a purchase/permit workflow through an authorized approval,
a missing delegation, an overlapping exception and a policy revision during
an open case. Assert deterministic evaluation for the pinned rules, explicit
deferral of a decision requiring human discretion, and separate receipts for
approval, submission and acknowledgment. Test that an imported policy cannot
grant authority to its own author and that context-restricted facts do not
leak into another party's view. No live ERP, government system or real legal
interpretation is needed.

Add a partial case trace that reveals a recurring informal handoff and a
discrepancy with a published policy. Give two observers different visibility
and vary staffing without changing the written rule. Verify that practice and
enforcement assessments can differ with coverage, keep missing facts unknown,
and do not rewrite or bypass the rule. If the practice is later adopted,
replay both the pre-adoption and post-adoption views with distinct authority
and effective time.
Use qualified links to several case objects and compare trace coverage before
inferring any skipped step. The [review fixture](institutional-model-review.md#deterministic-fixture-addition)
adds object-centric events, late evidence and decision-time visibility checks.

## X2 delegation and review exercise

Create a synthetic organization with a temporary delegate and two overlapping
rules. Preserve source, effective time, policy revision and the person
responsible for review. Evaluate the same request before, during and after
delegation.

Withdraw the role while a proposal is pending. Require reevaluation at execution
and explicit review of contradictory rules. Check that the decision record
explains the applicable rule without disclosing unrelated membership. Keep
inferred practices advisory.
