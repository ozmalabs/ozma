# Follow-up language: what the local evidence supports

[Taskmaster-2 music](research.md#first-requests-versus-follow-ups) (Byrne et al., Google LLC, CC BY 4.0) is the dialogue source. [corpus.py](corpus.py) separates the first USER utterance in each dialogue from subsequent USER utterances and counts lowercase word tokens. These are turn counts, including repeats.

| Surface cue | First (1,603) | Later (11,020) |
|---|---:|---:|
| Starts with `yes` or `yeah` | ≤62 (≤3.9%) | 404 + 664 = 1,068 (9.69%) |
| Starts with `no` | ≤31 (≤2.0%) | 649 (5.89%) |
| Contains `and`, `while`, `but` or `then` | 43 (2.68%) | 1,039 (9.43%) |

[turn_counts.json](turn_counts.json) retains only eight openers per group. Each absent first-turn opener can occur at most 31 times, including ties. Even at those upper bounds, affirmative and negative openings are more frequent in later turns. Either can answer a clarification; `no` can also decline an offer or introduce a correction. The aggregate lacks preceding prompts and replacement targets, so it cannot distinguish these uses. The connector row overlaps the others and mixes addition, contrast and sequencing. Counts for `also`, `too` and `instead` are unavailable in the dialogue aggregate.

**Ozma coverage.** Of 42 standalone [request fixtures](request_cases.json), three match the correction cues below: “No, the other screen”, “Show Laptop on Living Room TV, not Work PC” and “Use Headphones instead”. All expect `clarify`. Ten contain a grouped connector, including instructions to keep audio unchanged. Zero start with `and` or contain `also`, `too` or `as well`. These authored cases test isolated requests. To evaluate follow-ups, pair the same fragment with different preceding prompts or proposals and check whether the reply fills a missing field, replaces a target or adds a route while preserving the first. Neither fixture order nor adjacent Home Voice Commands or SLURP rows establish dialogue context.

## Reproduce offline

Run in `scripts/intent_cpu` with Python 3. A missing opener contributes the eighth-place count as an upper bound. Each regex counts matching fixtures once.

```sh
python3 -B - <<'PY'
import json, re
from pathlib import Path
data = json.loads(Path('turn_counts.json').read_text())
for group in ('first', 'later'):
    t = data[group]
    o = dict(t['top_openers'])
    yes, yeah, no = [o.get(w, min(o.values())) for w in ('yes', 'yeah', 'no')]
    print(group, t['n'], yes, yeah, no, t['and_while_but_then'])
cases = json.loads(Path('request_cases.json').read_text())
print(len(cases))
for pattern in (r'^no\b|\b(instead|actually|i meant|not)\b',
                r'\b(and|while|but|then)\b', r'^and\b|\b(also|too|as well)\b'):
    hits = [row for row in cases if re.search(pattern, row[0], re.I)]
    print(len(hits), hits)
PY
```
