# Disposable media egress policy

From the integration checkout, reproduce the five HTTP destinations in
[the provisional handoff](provisional-handoff.md) without reading any deployment files:

```sh
PY=../ozma/.venv/bin/python
OUT=$(mktemp -d /tmp/opencode/media-egress.XXXXXXXX)
"$PY" scripts/prepare_media_egress.py --synthetic > "$OUT/fixture.json"
```

The CLI prints one JSON object on stdout. Its only key is `egress_profiles`.
Each value in that map is a singleton array, for example
`"media-jellyfin": [{"protocol":"http","host":"jellyfin.invalid","port":8096}]`.
The other `media-` profiles use `seerr.invalid:5055`, `radarr.invalid:7878`,
`kodi.invalid:8080` and `home-assistant.invalid:8123`, also HTTP. This fixed
Host admission fixture cannot take endpoint overrides.

For a Rust test, require successful exit before parsing stdout, assert the
disposable copy of the candidate policy lacks `egress_profiles`, then assign
`policy["egress_profiles"] = fragment["egress_profiles"].clone()` in memory.
Check all five leases independently. Never write into `candidate/`, merge
with an existing profile map, or continue with an absent map after failure:
absence skips Host profile checks. This fragment grants no approval and
does not change the descriptor, cookie policy or production settings.

## Explicit endpoint projection

The separate `--config` mode reads one UTF-8 JSON file containing only
endpoint fields. This example uses invented hosts:

```sh
cat > "$OUT/endpoints.json" <<'JSON'
{
  "OZMA_JELLYFIN_URL": "https://jellyfin.invalid:8096",
  "OZMA_KODI_URL": "https://kodi.invalid:8080",
  "OZMA_HA_URL": "http://127.0.0.1:8123",
  "seerr": {
    "origin": "https://seerr.invalid:5055",
    "radarr_origin": "https://radarr.invalid:7878"
  },
  "OZMA_MEDIA_SEERR_ORIGIN": "https://seerr.invalid:5055"
}
JSON
"$PY" scripts/prepare_media_egress.py --config "$OUT/endpoints.json" > "$OUT/fragment.json"
"$PY" -m pytest -q tests/unit/test_media_egress.py
```

The three URL keys mirror `controller/media_router.py`; `seerr` projects
`VoiceConfig.seerr` in `controller/voice_terminal.py`. The optional discovery
origin from `controller/media_discovery_config.py` must match the voice Seerr
destination. All other fields shown are mandatory, including Radarr and HA.
Supply one reviewed endpoint per service. Reconcile any other provider
settings before use. Never pass full voice configurations, environment dumps,
tokens, passwords, or receiver content origins. No environment lookup, DNS,
network probe or provider defaults are used.

Only lowercase `https://` or `http://` origins with an explicit decimal
port 1–65535 (no leading zeros) and optional final slash are accepted. HTTP
is limited to `localhost`, `127.0.0.1` and `[::1]` across all five providers,
applying the conservative loopback rule from `jellyfin_catalog.py` and
`voice_seerr.py` to receiver and HA settings too. DNS names are ASCII and
lowercased; IPv4 uses dotted decimal and IPv6 stays bracketed per Rust
`valid_egress_host`. Wildcards, address ranges, URL credentials, paths,
queries, fragments, duplicate keys and unknown fields fail the entire run.
Failure returns nonzero with no policy on stdout. Shell redirection may
still create an empty file. Exact names do not pin DNS answers; operators
must separately review resolution, TLS, redirects and runtime enforcement.

## Complete policy for an isolated admission run

Use `make media-candidate-test` to generate and check both variants. Set
`REVIEW` to the resulting review directory. With the private `OUT` and
invented origins above, generate a separate policy for inspection:

```sh
"$PY" scripts/prepare_media_egress.py --config "$OUT/endpoints.json" \
  --candidate-policy "$REVIEW/candidate/capabilities/local-policy.json" \
  > "$OUT/provisional-policy.json"
```

The compiler verifies the exact [policy digest](inventory-review.md) before
adding the five profiles and `set_cookie_names.media = ["ozma_media_content"]`.
It refuses preexisting grants in either field, changed ticket routes and
synthetic mode. The Rust admission tests compare every field of this output
against both reviewed policies plus the two additions. Nothing installs this
policy. Keep output separate from the reviewed directory and production files.
