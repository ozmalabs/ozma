# How people ask for routing changes · 2026-12-29

## Evidence and limits

There is no Ozma usage telemetry in this study. Several sources answer different
questions: live speech for request shape, elicited commands for variation, and
public support discussions for what people actually need to connect. None
estimates how often Ozma users will request a specific route.

[Counts](corpus_counts.json) from [corpus.py](corpus.py), using one best-mic
transcript per phrase across the Home Voice Commands splits. Repeated utterances
remain because their frequency matters. SLURP uses the test split only.

| English text | n | Median words | ≤4 words | please | it/that/this/them/here/there | and/while/but/then | both from and to |
|---|---:|---:|---:|---:|---:|---:|---:|
| Home Voice Commands, live | 1,683 | 8 | 351 | 10 | 612 | 319 | 14 |
| Same collection, guided | 5,056 | 5 | 2,269 | 46 | 541 | 156 | 10 |
| SLURP test | 2,974 | 6 | 714 | 268 | 400 | 162 | 36 |
| SLURP audio, IoT, play subset | 669 | 5 | 257 | 100 | 29 | 44 | 2 |

These are overlapping token counts, not semantic annotations. “That” can be a
conjunction. The presence of “and” does not necessarily imply a second task.
The live collection is from one home, includes general questions and fragments,
and usually excludes wake words. Guided speech includes wake-word material and
spelling. SLURP audio examples include volume and mute requests. Treating every
mention of sound as a routing command would be a mistake. The 669-row subset
is included in the 2,974 rows. The actual data are not KVMA labels.

Sources: [domdomegg, Home Voice Commands](https://huggingface.co/datasets/domdomegg/home-voice-commands/tree/57e2e217768c2f80cb70a2f377d4cd41bbe1578c)
and [Bastianelli, Vanzo, Swietojanski & Rieser, SLURP (2020)](https://aclanthology.org/2020.emnlp-main.588/)
([text revision](https://github.com/pswietojanski/slurp/tree/8eb16545762be97ace75334109d73824217311f1)).
Both text sources [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
Changes: lowercasing, word counts and aggregates; no raw utterances stored in
this repository. Arrow projects metadata columns via HTTP ranges. No audio is
decoded or used. Corpus access is an explicit research step outside Setup.

## First requests versus follow-ups

The [Taskmaster-2](https://github.com/google-research-datasets/Taskmaster/tree/d92cb6af3005f1dc09c39e75e7daf4a04905e00b/TM-2-2020)
music file contains 1,603 dialogue records at the pinned revision (the README
lists 1,602). I separated the first USER transcript from all later USER turns
within each record. [Aggregate results](turn_counts.json):

| User turns | ≤4 words | it/that/this/them/here/there | Median words |
|---|---:|---:|---:|
| First (1,603) | 110 (6.9%) | 94 (5.9%) | 10 |
| Later (11,020) | 3,813 (34.6%) | 4,059 (36.8%) | 7 |

These are task-directed spoken conversations, including greetings, corrections,
answers and acknowledgements. The difference is descriptive; it does not say
that 36.8% of commands require coreference. The single-home corpus has no
reliable session history, so adjacent rows were never treated as follow-ups.
Attribution: Bill Byrne, Karthik Krishnamoorthi, Saravanan Ganesh, Amit Dubey,
Kyu-Young Kim and Andy Cedilnik, Google LLC, CC BY 4.0. Only text aggregates
are recorded here.

## Interaction patterns and product decisions

- **People describe outputs and exceptions.** A [Moonlight request](https://www.reddit.com/r/MoonlightStreaming/comments/1qcoe31/apollo_sunshine_stream_video_only_to/)
  separates TV video from host headphones. A [Steam Link question](https://www.reddit.com/r/Steam_Link/comments/bqk9ch/split_audio_between_host_pc_and_steam_link/)
  instead requires simultaneous sound in two rooms. These require different
  graphs. Accept “leave sound alone”; never silently reduce “both” to one output
  or claim a named route is preserved without observing it.
- **People want partial switches.** A [dual-monitor KVM question](https://superuser.com/questions/1834046/2-monitors-for-2-computers-and-one-keyboard-mouse)
  requests changing only the second monitor. [Keyboard sharing](https://superuser.com/questions/770518/sharing-keyboard-and-mouse-between-two-boxes)
  can be independent of video. Support explicit keyboard/mouse preservation;
  ask for names when ordinals lack a verified display layout. These are selected
  support posts, not a sample of commands or a frequency estimate.
- **Short instructions rely on context.** [In-home Alexa logs](https://doi.org/10.1145/3196709.3196772)
  show short commands such as stop, next and pause among frequent interactions.
  [Family communication breakdowns](https://doi.org/10.1145/3290605.3300473)
  document repetition and rephrasing. Handle missing context with a specific
  question. Allow omitted audio source only within the same request after an
  explicit video source. Never carry control authority over from a previous turn.
- **Negative examples matter.** [HomeBench](https://aclanthology.org/2025.acl-long.597/)
  distinguishes valid, invalid and mixed commands. A valid first clause cannot
  justify a partial proposal when a subsequent target fails. Synthetic tests
  serve as regression cases; they do not count as observations of user behaviour.

## Browser experiment

The [42 cases](request_cases.json) are original English developer examples
written before the parser changes, informed by the above themes. No public
speaker was asked to test Ozma. Chromium ran the built Ocelot module with a
fixed eight-device inventory and real controller profile definitions. The
module was called without GLiNER. `null` delegates to the standalone preview;
`clarify` means no graph plus a message, not a successful conversational repair.

| Expected outcome | [Before](request_before.json) | [After](request_after.json) |
|---|---:|---:|
| Exact stream bindings and preservation | 4/20 | 20/20 |
| Decline or ask for clarification | 10/18 | 18/18 |
| Pass through to another provider | 4/4 | 4/4 |

This is a development set used to fix parsing, including the order of “show me”
versus “show”. No incorrect stream proposals occurred in either pass. A separate
usability test should collect independently worded tasks from multiple people
using their own inventory and score correction turns as well as first attempts.

I also replayed 9,713 public phrases in an empty conversational context against
that fixture inventory. [Initial replay](corpus_replay_initial.json) exposed
over-eager handling of punctuation: even wake-word commas triggered a graph
response. After narrowing this rule, graph clarification responses fell from
580 to 384 for live phrases and 3,328 to 218 for guided phrases. SLURP stayed
at 189. [Replay counts](corpus_replay.json) show no graph proposals in either
pass. This checks unintended matches against unrelated inventory; the fallback
classifier is outside this probe. These totals are not a routing accuracy score.

Twenty additional paired checks in `request_probe.py` vary origin, prior video
preview and picture source IDs while keeping the wording fixed. They check
context precedence, missing IDs and refusal to borrow HID bindings. The UI
probe covers choosing a local endpoint, selecting a prior preview, following
up, correcting the destination and clearing context. Actual remote video was
not streamed in these tests.

From this directory with Python, PyArrow 27, Playwright and an Ocelot-enabled
UI build (`CHROMIUM` optionally specifies the executable):

```sh
python corpus.py
python request_probe.py /tmp/opencode/intent-research request_after.json
python request_probe.py /tmp/opencode/intent-research corpus_replay.json --corpus
```
