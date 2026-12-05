# Ambient assistance: what a capable fictional computer would need

**Status: architecture gap review.** Use the Star Trek computer or JARVIS as
a product test, not a claim of omniscience or a requirement to build a general
intelligence. A useful system understands the situation well enough to answer,
act, or offer a practical next step. It keeps technical detail inspectable
without making the user manage every source, protocol or uncertainty.

## What the thought experiment adds

| User expects | Ozma needs |
|---|---|
| “Will it be hot this afternoon?” | **Context resolution:** resolve place, local time and ordinary meaning from available authorized context. A local forecast can be sufficient. If no forecast is available, use a relevant local source or recent forecast to offer a qualified estimate when it supports one. Ask about location only if it materially changes the answer. |
| “When should I open the windows?” | **Choose the grain and method:** start with indoor readings and weather; bring in a ventilation or thermal model when its result could change advice. If the building model is missing, give a useful conditional answer instead of requiring the user to supply a model. |
| “Can I still get to work and give my presentation?” | **Cross-domain continuation:** join travel, calendar, building access, laptop readiness and service availability. Offer a workable alternative if a component fails, without treating a tentative timetable as a verified departure or an alternative as consent to book it. |
| “What changed, and what should I do?” | **Situation summary:** connect related events, rank the consequences for the user's active intents and surface the few decisions that matter. Keep attribution hypotheses distinct from known causes. Do not turn a single upstream outage into a prompt from every dependent device. |
| “Set this up so I don't have to think about it again.” | **Memory and follow-through:** retain approved standing preferences, scope, and what was already done. Pick up a workflow after interruption, distinguish scheduled from completed, and revisit it only on relevant change. Store personal context with explicit ownership, purpose, access and expiry. |
| “Show me why.” | **Progressive explanation:** give the answer first; expose sources, assumptions, alternatives and exact evidence only at the requested grain. A short answer and a detailed audit are projections of the same result. |

## An answer policy, not a universal inference engine

Use [identity-scoped standing preferences](temporal-intents.md#standing-preferences-belong-to-a-principal)
for contextual conventions such as units. Two people can see the same fact in
different units without changing the fact or disclosing each other's profile.

1. **Establish the question and context.** Use the current role, situation,
   time and available preferences. Attach contextual assumptions to the answer;
   don't silently reuse personal context in an unrelated setting or widen its
   disclosure. If two plausible interpretations would lead to the same useful
   answer, no clarification is needed.
2. **Use the least costly sufficient analysis.** Try fitting local facts and
   readily available forecasts, then approved estimates or more detailed
   tools when the outcome depends on the additional grain. A proof-grade claim
   and an everyday answer have different evidence needs. Asking the user,
   waiting for another service and collecting new data all have costs.
3. **Return the best supported useful result.** Give a direct answer when the
   evidence is sufficient. If it supports only a range or condition, say so
   briefly and offer a practical next step. If evidence is truly insufficient,
   name the missing decision-relevant fact. Never invent live measurements or
   hide a material condition. “I don't have a building model” is not a reason
   to stop answering an ordinary outdoor-weather question.
4. **Separate answering from acting.** Advice, forecasts and counterfactuals
   can inform an intent but do not grant execution authority. Continue approved
   autonomous work under its existing scope; surface material decisions the
   system cannot make within that scope. For high-consequence questions the
   relevant policy can require finer evidence and independent verification.

For example, if the question is “Will it be hot this afternoon?” and the
qualified local forecast peaks near 32 °C, answer **“Yes, around 32 °C this
afternoon.”** If the forecast straddles the user's comfort preference, an answer
like **“Warm early, likely hot by mid-afternoon if the clouds clear”** can be
more useful than either a false certainty or a refusal. An indoor cooling
decision may still require a different question and finer evidence.

## What to test and standardize

The SDK should carry the scoped question or intent, contextual assumptions,
applicable evidence, answer grain, and the difference between advice, proposed
effects and authorized execution. It should not require a particular dialogue
model, interpretation method, or wording. Ozma can ship defaults for context
resolution, clarification and escalation, with explicit overrides. Deterministic
fixtures pin the interpreted question and evidence, then check:

- A sufficient outdoor forecast yields a direct answer; missing facade data
  cannot block it or cause unnecessary requests for detail.
- Missing building data can reduce advice to a conditional answer without
  inventing indoor state. Conflicting evidence is surfaced only when material.
- A service disruption yields a scoped summary and admissible alternatives;
  related alerts are grouped and stale facts remain marked.
- The same result supports a one-line answer and a provenance view. Neither
  presentation discloses facts outside the user's aperture or issues a command.

See [Physical IR's sufficiency rule](physical-ir.md#sufficient-for-the-question),
[interoperability and attention](infrastructure-interoperability.md#attention-is-a-resource),
and the [SDK reference plan](sdk-reference-standard-plan.md).
