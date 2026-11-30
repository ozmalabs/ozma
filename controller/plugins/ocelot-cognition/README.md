# Ocelot Cognition Backend

Optional text → intent provider backed by Ocelot's graph-native cognition
engine via its OpenAI-compatible API.

Enable:

```sh
export OZMA_COGNITION=auto
export OZMA_OCELOT_URL=http://127.0.0.1:8790/v1
export OZMA_OCELOT_TOKEN=...
```

The provider asks Ocelot for one JSON intent object and validates it. If Ocelot
is unavailable, returns non-JSON, or is unsure, `CognitionRouter` falls back to
the deterministic `RuleCognition` parser. Ocelot is therefore an optional
understanding seed, not a hard dependency.

Endpoint: `POST /api/v1/intent` with `{ "text": "play Dune on the TV" }`.
