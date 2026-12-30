# One provider read across languages

Run from the Ozma checkout with `sdk/` populated, Node.js 18+, Python 3.10+
and Python `jsonschema` 4.18+ installed. No device, network service or build required.

```sh
node examples/provider-interop/provider.mjs offer
python3 -B examples/provider-interop/consumer.py --allow-fixture-read
python3 -B examples/provider-interop/consumer.py --allow-fixture-read --pass-id missing
python3 -B -m unittest discover -s examples/provider-interop -v
```

The first command prints the declaration. The next two print `{"return": "partial"}`
and `{"fail": "unknown-pass", "payload": null}`. A declared failure is a valid
exchange; denied access or invalid data causes a nonzero exit.

The [Python consumer](consumer.py) starts the [Node producer](provider.mjs) twice.
`offer` returns a single JSON declaration on stdout. After validation, `coverage`
reads a JSON string on stdin and writes one JSON decision on stdout. The optional
`--case` selects a zero-based [SDK report scenario](../../sdk/conformance/golden/vacuum-grain-draft.json)
via a separate process argument (default 2). It isn't part of the operation input.
The producer derives coverage from reports; only the tests consult expected answers.
The two programs share SDK artifacts and no implementation code.

The [local profile](../../docs/matrix-lessons/providers/profile.md) pins the schema and
operation revisions. `--allow-fixture-read` simulates a prior grant; the accepted
job result is synthetic. No job is started. The consumer checks the response form
and type; the tests independently compare the behavior with all five SDK cases.
This does not authenticate a provider or verify physical cleaning.
