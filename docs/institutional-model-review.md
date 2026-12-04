# Review: informal institutions, process mining, and rules in use

**Finding:** [Organizations and Rules IR](organization-and-rules-ir.md) is
coherent if its loose model is the default. It should describe an institution
before it can automate it. The closest precedents split into two families:
institutional analysis distinguishes formal and informal rules, while process
mining compares event traces with process models. Neither makes observed
behavior proof of authority, intent, or causation. The gaps to close are how
events relate to several cases, who could know what at decision time, what kind
of rule or practice is inferred, and who is entitled to enforce or amend it.

## Comparable systems and research

| Source | What Ozma can reuse |
|---|---|
| [Ostrom's Institutional Analysis and Development work](https://www.nobelprize.org/uploads/2018/06/ostrom_lecture.pdf), [Institutional Grammar 2.0](https://par.nsf.gov/servlets/purl/10284679), [rules-in-use coding protocol](https://dlc.dlib.indiana.edu/dlcrest/api/core/bitstreams/8964a3a8-bf76-4a34-9b83-f898864367bb/content) | Model a bounded situation: participants, positions, actions, information and consequences. Distinguish *constitutive* rules that create institutional facts (what counts as a valid appointment or approval) from *regulative* rules about what people may or must do. Informal rules can be reported by participants, observed in cases or inferred; those are different kinds of evidence. |
| [Institutional Network Analysis case study](https://thecommonsjournal.org/articles/10.5334/ijc.1351) | Compare stated and in-use rules by situation and actor, not by one score for a whole organization. Informal cooperation can fill a gap where no written procedure exists. Distinguish monitoring and enforcement; evidence of one is not evidence of the other. The study uses interviews and coding, not transaction logs alone. |
| [OCEL 2.0](https://www.ocel-standard.org/) and [IEEE XES](https://www.tf-pm.org/resources/xes-standard/about-xes) | Use object-centric events when one approval, inspection or invoice relates to several objects. Preserve qualified roles and relationships, changed attributes, and source IDs. XES can be a case-log interchange view; projecting a shared event into many cases must not multiply the underlying decision or inflate counts. |
| [OMG BPMN](https://www.omg.org/spec/BPMN/), [CMMN](https://www.omg.org/spec/CMMN/), and [DMN](https://www.omg.org/spec/DMN/1.5/) | A prescribed sequence, an evolving evidence-driven case and a decision table are different projections. A discovered process can explain a trace without becoming an executable policy. Import only the supported semantics. |
| [OpenFisca](https://openfisca.org/en/), [LegalRuleML](https://docs.oasis-open.org/legalruleml/legalruleml-core-spec/v1.0/os/legalruleml-core-spec-v1.0-os.html), and [OPA decision logs](https://www.openpolicyagent.org/docs/management-decision-logs) | Version and test formally adopted rules over explicit facts, distinguish a policy calculation from a binding institutional decision, and retain rule/input references with redaction. These systems help evaluate explicit rules; they do not infer what people actually do or grant authority to publish a decision. |

## Make the distinctions explicit

1. **Interesting behavior is not necessarily a rule.** Keep a recurring
   pattern, a participant-reported norm, a locally accepted working convention
   and a formally adopted rule distinct. An informal convention can be real
   without formal adoption; Ozma may still lack evidence about its scope or
   enforcement. Let observers attach competing explanations. Record cohort,
   sample window, selection criteria, exceptions and data gaps. Avoid a
   one-to-one ladder that automatically promotes frequent behavior to policy.
2. **Model one occurrence against several objects.** A purchase, supplier,
   contract, site, budget and permit case can all be involved in one decision.
   Record qualified links and source identities. Keep event time, ingestion
   time and decision-time availability separate; clocks and logs can disagree.
   Preserve partial order and uncertain joins. A flattened case history is a
   projection, not proof that every observed event belonged only to that case.
3. **Conformance needs a denominator and coverage.** Distinguish confirmed
   divergence, observed-but-unexplained deviation, an authorized exception,
   an unobserved step, and an inapplicable or unassessed rule. State which cases
   were eligible and visible, how they were selected, and the comparison window.
   A sample selected from investigated cases cannot establish the institution's
   general compliance rate. If an event is missing, report the coverage gap
   before treating the process model's expected step as skipped.
4. **Decompose enforcement.** Separate authority, monitoring coverage,
   detection, discretion, capacity to follow through, actual action and
   consequences. A single “strictness” metric hides where a rule can be binding
   yet rarely checked or checked but not acted on. Represent who can change a
   rule, grant an exception, or hear a challenge independently of who routinely
   works cases. Overlapping authorities may disagree; no default applies a
   made-up universal precedence rule.
5. **Keep views and intervention separate.** Preserve what the original actor
   could know at decision time, what an authorized reviewer can see now, and
   what Ozma inferred later. Compare at an authorized grain and redact links
   and aggregates that could reveal individual cases. Keep pattern discovery
   out of automated sanctions or permission changes. If a practice inspires a
   proposed rule change, link the evidence and record a new authorized adoption.

## Deterministic fixture addition

Replay one approval event linked to a purchase and permit with distinct roles,
two observers with different log coverage, and a late record from an off-system
review. Keep the written two-approval rule constant while staffing and actual
monitoring coverage change. Verify that (a) the event is counted once per
declared unit of analysis; (b) the initial missing step is not labeled a proven
breach; (c) later evidence can update today's assessment without rewriting what
was knowable then; and (d) an observed informal handoff can be represented
without being adopted or granting authority. Add a synthetic constitutive rule
about what creates a valid approval and a separate regulative obligation about
what must be done next. Pin the evidence, observation aperture and adopted
rules; process discovery methods can differ and none is required by the SDK.
