# What voice assistants promise, and what Ozma still needs

Ozma already separates intent from attention, source from destination, and
planner proposals from authority. The voice terminal can execute useful
single turns and some long-running workflows. The next gap is the interaction
*around* those effects: how people know they were heard, refer to something
in front of them, change their minds, or continue privately elsewhere.

## Three lenses

| Source | Observation | Implication for Ozma |
|---|---|---|
| *Star Trek IV: The Voyage Home* (1986), Scotty at the Macintosh; [scene discussion](https://psyche.co/ideas/what-the-journey-from-star-trek-to-siri-says-about-our-culture) | Scotty speaks to the computer, then into the mouse. The audience understands his intention; the machine gives him no reason to know how to address it. | Make listening state, supported requests and alternate inputs perceptible at the point of use. |
| *2001: A Space Odyssey* (1968), [Smithsonian discussion of HAL](https://airandspace.si.edu/stories/editorial/2001-space-odyssey-hal-and-future-ai) | HAL understands the door request. The breakdown is about competing objectives and who retains control. | Explain which constraint prevented an action, what changed, and what legitimate recourse exists. Separate stopping speech, stopping work and reversing an effect. |
| [Amazon's Alexa+ introduction](https://www.aboutamazon.com/news/devices/new-alexa-generative-artificial-intelligence) | Amazon describes continuing a conversation across devices and proactive suggestions. | Transfer the referent and outstanding decision without transferring authority to every listener on the next device. |
| [Apple's Siri announcement](https://www.apple.com/newsroom/2024/06/introducing-apple-intelligence-for-iphone-ipad-and-mac/) | Apple describes handling verbal stumbles, context across requests, onscreen awareness and actions across apps. | Support repairs within an utterance and references to selected objects across modalities. Separate a one-turn repair from a preference worth retaining. |
| Bolt, [*Put-That-There*](https://media.mit.edu/speech/papers/1980/bolt_SIGGRAPH80_put-that-there.pdf), 1980 | Speech and pointing jointly specify an object and destination. | Bind “that” to a scoped object at a specific time. A changed screen can invalidate the binding. |
| Porcheron et al., [*Voice Interfaces in Everyday Life*](https://doi.org/10.1145/3173574.3174214), 2018 | Household members coordinate device use within ongoing talk. | A nearby “yes” is not necessarily addressed to Ozma or given by the person who owns the pending decision. |
| Luger and Sellen, [*Like Having a Really Bad PA*](https://www.microsoft.com/en-us/research/publication/like-having-a-really-bad-pa-the-gulf-between-user-expectation-and-experience-of-conversational-agents/), 2016 | Interviews exposed a gulf between expectations and experience. | “What can I do from here?” needs an answer derived from current bindings and permissions, including meaningful limits. |
| Horvitz, [*Principles of Mixed-Initiative User Interfaces*](https://www.microsoft.com/en-us/research/publication/principles-mixed-initiative-user-interfaces/), 1999; Weiser and Brown, [*The Coming Age of Calm Technology*](https://people.csail.mit.edu/rudolph/Teaching/weiser.pdf), 1996 | Initiative has costs under uncertainty; useful information can move between the periphery and the center of attention. | Extend existing switching-cost policy to the conversation: act quietly, ask, wait, or offer a passive surface. Success need not produce a voice announcement. |
| Koenecke et al., [*Racial disparities in automated speech recognition*](https://pmc.ncbi.nlm.nih.gov/articles/PMC7149386/), 2020 | Five commercial recognizers showed substantial group differences on the studied speech. | Synthetic speech passing on one machine says little about equitable task completion. Test real speakers and alternative input under consent; the study is not a benchmark of NeMo or atypical speech. |

Fiction supplies design scenarios, product announcements document promises,
and studies supply evidence within their populations and tasks. None qualifies
Ozma's implementation or establishes universal timing thresholds.

## Priorities and acceptance cases

The [TV and smart display plan](appliance-endpoints-plan.md#voice-and-inference)
assigns the shared-room, competing microphone and playback tests to devices.

1. **Interrupt and repair a turn (first slice).** While Ozma speaks or plans,
   accept “stop talking,” “cancel the request,” and “no, the other room” as
   distinct operations. Bind a repair to an occurrence and a slot, preserve
   unaffected constraints, and report effects already committed. Test a
   correction before dispatch, after dispatch with unknown outcome, and after
   completion. Silencing the reply must not cancel the independent download.
2. **Ground and hand off references.** “Show that camera here” combines an
   authorized selected object with the addressing terminal. “Continue on my
   phone” can move the pending decision without duplicating playback or exposing
   camera history on a shared speaker. Test stale selection, two plausible
   referents, a changed audience, and two satellites hearing the same request.
3. **Explain capabilities and choices.** Answer “What can you do here?”,
   “Why that source?”, and “What are you waiting for?” from the permitted
   graph, plan and receipts. Test an expired subscription and a private camera
   hidden from guests. Unknown availability must not be presented as denial.
4. **Make proactive attention accountable.** Give standing rules quiet hours,
   a visible owner, review and pause controls, and an interruption budget.
   Test three concurrent download updates while someone is on a call: group
   routine progress for later; let only an explicitly urgent alarm interrupt.
5. **Qualify the human loop.** Exercise live speech with pauses, self-repair,
   a television playing, overlapping speakers, and a person who prefers text
   or a button. Measure wrong effects, repair turns, time to stop, and
   unnecessary interruptions alongside task completion and recognition error.
   Run enrollment, consent and deletion tests before retaining personal audio.

## Conversation in the Seldon manifold

Use Ocelot's Seldon manifold as the model for this interaction: from the
current state, represent the family of reachable futures over a horizon at
an explicit resolution. A conversation contributes observations to that state
and can change which continuations are reachable. The transcript records one
realized history. Confidence, when available, is an overlay on the candidate
futures. It does not determine their existence or authorize their effects.

Use communication events as the unit of integration. An utterance, gesture,
interruption or provider observation may continue an existing exchange without
forming a new turn. Preserve the event's relation to prior events, referents,
addressed surface, grounding evidence and pending questions. A turn ID is
useful for turn-compatible events. Only events that actually produce
deliberation need a candidate ledger; retain `no_candidate` when evidence
supports none. Link the selected continuation, if any, to the existing Ozma
intent occurrence, attention request and observed effect commit point.

For example, while a door view is playing, “No, the other door” can revise
the subject while retaining the destination. Whether the new view can be
shown, needs clarification, or must be withheld depends on current evidence
and authority. “Stop talking” closes the current presentation; the future in
which an independently authorized download completes remains reachable. A
late provider receipt updates what has happened even if nobody speaks. Test
all three from the same starting state, including an unresolved referent and
a receipt arriving during a spoken correction.

Ocelot reference checkout: `../ocelot/papers/formal/02_seldon_manifolds_theory_referenced.tex`
(theory), `../ocelot/evaluation/conversational_manifold_phase0.py`
(communication-event evaluation contract), and
`../ocelot/seeds/conversation_deliberation_phase4a.json` (bounded deliberation
and candidate lifecycle). These define the design reference; the Ozma voice
terminal has not been qualified against the Ocelot substrate.

For simpler peers, the [SDK conversation view](../sdk/spec/prose/core/reference.md#simple-conversation-view)
maps the same interaction to messages, questions and scoped status updates.
Exercise the stop/clarify/cancel cases through both views; compare the visible
replies and effects, without requiring matching internal deliberations.
