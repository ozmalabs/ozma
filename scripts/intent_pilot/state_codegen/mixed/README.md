# N6–N9: mixed JS UI and retained native state placement

`run.py` keeps display formatting, `Intl`, DOM-like updates, and callback
tracing in a classic JS UI host (`host.cjs`) under Node or Bun. The step
function runs either in-process from the supplied classic JS source (`js`) or
in one retained native child (`single` crosses every event; `batch` crosses up
to 64 events per write/read). There is no fallback and no replay.

The worker protocol is one JSON line per event, immediately, with no ready
frame and EOF shutdown. The harness measures request/response boundary bytes,
crossings, process-tree PSS including the child, and three concurrently live
independent sessions per arm after identical event work. It compares exact
display and callback digests across JS-only, retained single, retained batch,
Node, Bun, and verifies spawn failure before dispatch and crash/timeout/
malformed-response abort without replay.

```bash
python3 run.py \
  --worker fixture/worker.py \
  --source fixture/source.js \
  --input fixture/input.jsonl \
  --bun /path/to/bun \
  --output /tmp/opencode/mixed-report.json
```

`fixture/` contains a small classic JS `step` source, matching dummy native
worker, and event stream for offline testing. If `--bun` is unavailable, Node
and native arms run and the report records a warning instead of a Bun arm.
All waits are bounded; stdout/stderr are drained concurrently to avoid pipe
deadlocks. `--repeats`, `--pss-samples`, `--sample-after`, and `--instances`
are configurable.
