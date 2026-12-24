# J14 · Application formatter inventory

**No eligible J13 reply formatter identified.** The three pinned Copilot
1.0.63 files contain zero contiguous `ENDREPLY`, `const record_` or `CTXMARK_`
occurrences, even counting comments and parser recovery regions. `CTXMARK_`
belongs to the prompt and is counted independently. No function matched the
ordered reply fragments or the exact owned [reference](reply.js).

| File | Root bytes / input bytes | Nodes visited | Functions | ERROR / missing |
|---|---:|---:|---:|---:|
| npm-loader.js | 1,310 / 1,310 | 501 | 5 | 0 / 0 |
| index.js | 16,030 / 16,030 | 10,115 | 108 | 0 / 0 |
| app.js | 9,904,363 / 9,904,363 | 4,606,754 | 37,314 | 4 / 0 |

Ozagia parses each SHA-256-verified input as `.js`. The cursor visits all
descendants including anonymous nodes. Rust reads bytes and node spans via
stdin. [Evidence](report.json) retains only metadata and counts:

- `raw` and `literal` count case-sensitive substrings in all bytes and in
  well-formed string/template segments respectively, in order: `CTXMARK_`,
  `ENDREPLY`, `const record_`, `sample`, `count:`.
- `parts` counts exact segments in reference order: opening TypeScript fence
  plus LF, record prefix, underscore, sample/name and count punctuation,
  record terminator plus LF, closing fence plus LF and `ENDREPLY`. Only
  escaped LF, double quote and backtick spellings receive simple replacements.
- `ordered_functions` requires these six segments in source order within one
  function, excluding nested functions. `loop_return_candidates` additionally
  requires a loop and return. `reference_matches` compares whole function
  bytes with the owned fixture (including multiplication by 13, four-digit
  turn padding and no final LF in the reply).

Full root spans include recovery. Split or encoded constants, dynamic code,
other files and semantically equivalent algorithms may escape this screen.
Changed arithmetic still passes the broad screen in tests. Even exact source
alone cannot certify purity, bindings, inputs or engine identity. This review
authorizes no dispatch and never executes or modifies application JavaScript.

## Offline reproduction

From this directory, use Rust 2021 tooling and the Ozagia environment with
the parser versions in the report. `PY` denotes its Python executable.

```sh
"$PY" -B inventory.py --fixtures-only
"$PY" -B inventory.py --package "$COPILOT_PACKAGE" --check
rustfmt --edition 2021 --check scan.rs
```

The first command uses only owned examples, including changed delimiters,
newlines, split scopes, comments and malformed syntax. The second repeats
them and compares all pinned results. Omit `--check` to print sanitized JSON.
