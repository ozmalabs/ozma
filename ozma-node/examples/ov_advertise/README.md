# OV publication and resource advertisements

From `ov-runtime/ozma`:

```sh
cargo build --offline --locked --target-dir /tmp/opencode/ovnative -p ozma-node --example ov_advertise
bin=/tmp/opencode/ovnative/debug/examples/ov_advertise
python3 ozma-node/examples/ov_advertise/loopback.py "$bin"
```

The Python 3 harness starts a real collector and runs separate issuer and sender
processes. It checks a wrong DER pin, wrong issuer key, node, grant, site, role,
future/expired/overlong snapshots, token reuse, duplicate and reversed revisions,
an encrypted source → viewer route, withdrawal, delayed updates and live expiry.

## Use with peers

One listener handles one grant identifying one encoded publication. On the
trusted collector, in a private directory, using the binary above:

```sh
umask 077
head -c 32 /dev/urandom > key
cat > config.json <<'EOF'
{"node":"hub","grant":42,"source":1,"bps":4000,"sites":{"1":{"view":false,"relay":false},"2":{"view":true,"relay":false}}}
EOF
"$bin" listen 127.0.0.1:44333 hub.der key config.json
```

Choose the collector's reachable bind address for separate machines. The first
stdout line is the bound UDP socket. Each subsequent JSON line records an
accepted revision and the current plan (`parent` maps child to sender).
In a second trusted shell with `bin` set as above, after the listener starts:

```sh
umask 077
"$bin" issue hub.der key hub 42 1 > site1.token
```

Deliver **only** the DER pin and the appropriate site's private bearer token
through an authenticated confidential channel to that site. Keep the raw key
on the issuer and collector. The issuer must authorize the grant/site pair
before issuing; this CLI represents that trusted operation. Use a dedicated key.
On site 1 with `bin` set, replacing the destination for remote use:

```sh
now=$(date +%s%3N) # GNU date, Unix ms
cat > report.json <<EOF
{"grant":42,"site":1,"revision":1,"observed_ms":$now,"expires_ms":$((now+20000)),"action":{"update":{"publish":true,"relay":false,"view":false,"opaque_forward":false,"ingress_bps":0,"egress_bps":5000,"links":[{"to":2,"free_bps":5000,"cost":1,"encrypted":true}]}}}
EOF
"$bin" send 127.0.0.1:44333 hub.der site1.token report.json
```

For site 2 issue a separate token ending in `42 2`, report `site:2`, set
`publish:false`, `view:true`, `ingress_bps:5000` and `links:[]`. For withdrawal
replace the entire action value with `"withdraw"`. Supply fresh times, a new
token per attempt and a strictly increasing revision per grant/site including
withdrawals and sender restarts. A lost response can mean the update committed.

## Contract and limits

* Ozma QUIC default session, DER trust anchor and generated `localhost` TLS
  name even for remote sockets. One CONTROL payload (≤65536 bytes) containing
  JSON `{"token":"...","snapshot":<report.json>}`; reply byte 1 accepted or
  0 rejected. The sender exits nonzero on rejection or transport failure.
* Ozma `TokenIssuer` / `TokenVerifier`, default issuer/kid, purpose
  `ov.advertise.v1`, audience unpadded base64url SHA-256 of DER, bound collector
  node, decimal grant as session and site as client. Tokens last 60 s; nonce
  memory is bounded to 4096 entries. View requires View permission. Publication
  and relay eligibility come from trusted collector configuration. Capacity,
  link encryption and opaque forwarding are peer assertions. Configure roles
  from current authority; there is no live controller revocation feed here.
* Synchronize clocks. Observations must be current, lifetime ≤30 s and end by
  token expiry. `Registry` evaluates expiry at planning time; stdout changes
  only on accepted updates. Revision history is in memory. Restart rotates the
  pin and invalidates previous tokens; provision fresh credentials and current
  snapshots. The local `Reservations` ledger admits the configured viewer cohort
  atomically and reports `reserved_edges`. No durable revision store, discovery,
  distributed commit or media forwarding. Recheck authority before dispatch.
* This standalone example serializes admission and bounds each request to ten
  seconds. Use on trusted networks; no production load management or automatic
  retry. The example does not change the running node service.
