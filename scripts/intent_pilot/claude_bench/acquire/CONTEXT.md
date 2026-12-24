# Long-session memory: Claude Code and GitHub Copilot CLI

## One live terminal

The same generated workload ran in a 120-column, 40-row pseudo-terminal for
each CLI. After an initialization prompt, 650 replies contained 1,000 lines
of synthetic TypeScript each (about 32.2 MiB total). The terminal emulator,
Python adapter and loopback model are excluded. Table values are Linux RSS
in MiB across the CLI process tree, sampled 120 ms after each rendered end
marker. These are sampled maxima. Short-lived peaks may be missed.

| CLI | Start | Largest sample | Turn 650 | Idle 10 s |
|---|---:|---:|---:|---:|
| [Copilot 1.0.129](terminal-long.json) | 329 | 1,009 | 1,002 | 874 |
| [Claude Code 2.1.357](terminal-claude-long.json) | 162 | 301 | 278 | 259 |

The Copilot terminal had one process at the high point. Anonymous PSS grew
from 142 to 813 MiB by turn 650, while file-backed PSS went from 183 to
186 MiB. Eleven large drops in outbound request size occurred while process
memory generally grew. The last request was 1.79 MB. Request size and
retained memory are different quantities. This does not isolate heap objects,
allocator reserves or a leak.

After ten idle seconds, the test issued `/exit`, resumed the same local
session ID with `--resume`, sent one prompt and sampled after ten idle
seconds. RSS fell from 874.4 to 397.1 MiB (54.6%); anonymous PSS fell from
684.8 to 207.4 MiB. All 49 distinct recent markers from the prior request
appeared in the resumed request. This checks recent context continuity, not
full transcript equivalence or preservation of tools and live state. A
[120-turn control](terminal-resume.json) also fell from 483 to 343 MiB.
No automatic recycling was enabled.

## Other controls

- [420-turn Copilot terminal](terminal-extended.json) and [ACP](context-copilot-extended.json)
  saw the same marker counts at every turn. Idle RSS was 610 versus 278 MiB.
  [Claude terminal](terminal-claude-extended.json) and [stream JSON](context-claude-extended.json)
  saw 244 versus 156 MiB. These modes have different features and prompts;
  this comparison cannot assign the entire difference to rendering.
- Copilot [streaming](terminal-large.json) and [stream off](terminal-nostream.json)
  at 120 turns retained 484 and 503 MiB idle. Streaming off did not help here.
- [Three idle ACP instances](copilot.json) used 364 MiB median aggregate PSS
  with a common executable versus 444 MiB with separate binary copies. Most
  of this difference was file-backed. Normal same-install launches already
  have the common backing. No heap sharing is implied.
- [Claude's public test suite](footprint.json) had median sampled peak PSS
  718 MiB original, 801 MiB packaged, 311 MiB packaged with Linux affinity
  limited to two CPUs. Median profiled times were 25.24, 18.46, 25.90 s.
  Three rotated trials per arm passed 772 cases. Lower concurrency accounts
  for much of the memory change. This is separate from session memory.

## Reproduction and limits

These are local synthetic trials, one run per long scenario. Each uses a
temporary home and empty disposable folder. The endpoint supplies generated
responses over loopback, estimates usage as request bytes divided by four,
and performs no real inference. No credentials, user transcripts, external
model calls or tool executions are required. The two hosts have different
context limits and compaction behavior. Copilot has a configured million-token
prompt ceiling; Claude uses its default. Marker counts include repeated
mentions, except for the distinct-set check at resume. No semantic judgment
about generated summaries is possible. Earlier default-window and expanded
headless runs are in `context.json`, `context-large.json`, `context-code.json`.
An attempted 820-turn run exceeded the time budget and was excluded.

Use the pinned Claude CLI and variables in [the acquisition instructions](README.md),
Linux with psutil, pexpect and taskset, and a disposable scratch directory.

```sh
npm install --prefix "$D/copilot" --ignore-scripts @github/copilot-linux-x64@1.0.129
CP="$D/copilot/node_modules/@github/copilot-linux-x64/copilot"
python3 "$A/terminal.py" --copilot "$CP" --turns 650 --lines 1000 --settle 0.12 --resume --output "$D/copilot.json"
python3 "$A/terminal.py" --claude "$CC" --turns 650 --lines 1000 --settle 0.12 --output "$D/claude.json"
python3 "$A/context.py" --copilot "$CP" --claude "$CC" --turns 420 --lines 600 --large --output "$D/headless.json"
python3 "$A/copilot.py" --binary "$CP"
python3 "$A/footprint.py" --repo "$D/repo" --claude "$CC" --esbuild "$E"
```
