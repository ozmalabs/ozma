# Ozma controller service adapter

This isolated Cargo workspace contains the controller-side Connect adapter and
a runnable `ozma-controller-service` sidecar. It polls Connect for pending
grants, verifies the pinned v2 channel transcript, consumes grants over
adapter mTLS, renews short leases, and serves up to sixteen channels.

For each admitted channel, it accepts one controller-user `auth.login`, keeps
the resulting controller JWT in memory, and calls only the fixed
`/api/v1/remote-control` endpoint for `controller.summary`, `nodes.list`, and
`nodes.get_status`. It never sends controller credentials or JWTs to Connect.
Connect authorization does not replace controller-user authentication. The
Python controller must have named-user authentication enabled with a
`UserManager`; target authorization continues to require the user's read scope
and per-node `use` permission.

The adapter drops private and mDNS ICE candidates before applying or
publishing SDP, verifies the grant-pinned app key and client Finished MAC,
waits for encrypted `ClientReady`, consumes the grant, then sends `Admitted`.
Lease renewal failure closes both WebRTC objects. TURN is not configured.
On 2026-12-03, a disposable synthetic v2 grant passed the staging mTLS
admission smoke: invalid proof denial, nonce-bound consume, replay denial, and
lease renewal, all with `Cache-Control: no-store`. The synthetic rows were
deleted, its temporary leaf revoked, and the original staging CA/CRL restored.
This accepts the HTTP admission path only; no external DataChannel session or
real controller deployment has been demonstrated.

## Run the sidecar

Build on the deployment host or in a compatible Rust build environment:

```sh
cargo build --release --manifest-path ozma-controller-service/Cargo.toml
```

Run `target/release/ozma-controller-service` with these environment variables:

| Variable | Purpose |
| --- | --- |
| `OZMACONNECT_ADAPTER_API_URL` | HTTPS origin of the private adapter API |
| `OZMA_CONTROLLER_API_URL` | Local controller API origin; loopback IP only |
| `OZMACONNECT_ADAPTER_CLIENT_CERT_FILE` | Registered adapter mTLS certificate PEM |
| `OZMACONNECT_ADAPTER_CLIENT_KEY_FILE` | Matching adapter private key PEM |
| `OZMACONNECT_ADAPTER_SIGNING_KEY_DER_FILE` | Registered Ed25519 PKCS#8 DER app-signing key |
| `OZMACONNECT_ADAPTER_SERVER_CA_FILE` | Optional private CA PEM for adapter API mTLS |
| `OZMACONNECT_ADAPTER_STUN_URLS` | Optional comma-separated `stun:`/`stuns:` URLs |
| `OZMACONNECT_ADAPTER_UDP_PORT_MIN` and `OZMACONNECT_ADAPTER_UDP_PORT_MAX` | Optional inclusive local ICE UDP port range; configure both or neither |

Key files must be regular, non-symlink files no larger than 128 KiB and have
owner-only permissions on Unix. Keep the process unprivileged, store keys in a
secret manager or protected files, and run it on the same host/network namespace
as the controller API. STUN is optional. For a restricted firewall, set both
UDP range variables to an inclusive range starting at port 1024 or higher and
open that range to the adapter host; leave both unset to use ephemeral ports.
Validate NAT mapping and direct ICE reachability in the target deployment
before selecting alpha users. TURN is intentionally absent until Connect can
issue scoped paired-peer credentials and a relay enforces them.

## Local checks

The `service_rpc` module is included directly from
`../ozma-client/src/service_rpc.rs`, so this workspace exercises the public
client framing source while retaining a separate dependency lockfile.

```sh
cargo fmt --manifest-path ozma-controller-service/Cargo.toml -- --check
cargo check --manifest-path ozma-controller-service/Cargo.toml --offline
```

The loopback DataChannel exercise uses in-process peer connections and a
mocked consume marker; it does not substitute for deployed Connect v2 or
external-network acceptance.

## systemd installation profile

The example unit runs without Linux capabilities and restricts filesystem,
process, and address-family access while retaining network access for Connect,
the local controller API, and ICE. Review and install it on a controller host
only after a registered staging adapter identity and its credentials are
available:

```sh
sudo useradd --system --no-create-home --shell /usr/sbin/nologin ozma-connect-adapter
sudo install -o root -g root -m 0755 target/release/ozma-controller-service \
  /usr/local/bin/ozma-controller-service
sudo install -d -o root -g root -m 0755 /etc/ozma
sudo install -o root -g root -m 0600 \
  ozma-controller-service/systemd/controller-service.env.example \
  /etc/ozma/controller-service.env
sudo install -d -o ozma-connect-adapter -g ozma-connect-adapter -m 0700 \
  /etc/ozma/controller-service
sudo install -o root -g root -m 0644 \
  ozma-controller-service/systemd/ozma-controller-service.service \
  /etc/systemd/system/ozma-controller-service.service
```

Edit the environment file for the registered staging/alpha adapter and install
the three key/certificate files at the configured paths, owned by
`ozma-connect-adapter` with mode `0600` (the directory is mode `0700`). Confirm
the controller's named-user authentication and remote-control scope settings,
then open and test the configured ICE UDP range on the host firewall and any
NAT before starting the service. Enable/start it with systemd only after the
v2 staging acceptance fixture and external-network run are available. The
systemd profile is a deployment template; no controller host has been deployed
or externally accepted by this repository change.
