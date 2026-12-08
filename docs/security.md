# Security Architecture

This document defines the Ozma security model: device identity, enrollment, transport encryption, control plane authentication, and OTA firmware signing.

The previous threat model — "trust the LAN because it is physically isolated" — is replaced here with a cryptographic trust model that works on a local isolated LAN, over a corporate VLAN, over a cloud relay, and across the internet. Physical isolation remains a valid and simpler deployment option, but the protocol no longer requires it.

For how these mechanisms compose across intent resolution, data paths and
policy changes, see the [graph security and lifecycle review](graph-security-and-lifecycle-review.md)
and the SDK draft [Control contract](../sdk/spec/prose/core/control.md).

---

## Guiding Principles

1. **Device identity is a keypair, not a location.** A node is trusted because it holds a private key whose corresponding public key the Controller has approved — not because it is at a particular IP address.
2. **Every data path is encrypted.** No Ozma traffic travels in plaintext outside the Controller host.
3. **Network topology is decoupled from trust.** The same node can be on the local LAN today and behind a 4G modem tomorrow; the security model does not change.
4. **Operator approves enrollment; the system handles the rest.** A human grants a node permission to join once. After that, key rotation, reconnection, and OTA updates happen without operator involvement.

> **Data privacy and government access commitments are in [Privacy Architecture](privacy.md).**
> This document covers the cryptographic security model. Privacy.md covers what
> Connect can see, what it cannot, and what happens when a government asks.

---

## Device Identity

Every node (hardware Compute Node, Soft Node, Virtual Node, Room Mic) has a unique **WireGuard keypair** generated at first boot or provisioning.

- The **WireGuard public key** is the canonical device identity. It is used everywhere a device ID is needed.
- The **private key** never leaves the device. It is stored in a protected location (encrypted filesystem partition on Linux SBCs, secure element or flash write-protect on Teensy, OS keychain on Soft Node).
- WireGuard uses Curve25519 for key exchange and ChaCha20-Poly1305 for authenticated encryption.

A device fingerprint for display purposes is the first 8 characters of the base64-encoded public key, e.g. `ozma:wK3fP2aX`.

---

## WireGuard Mesh

All Ozma traffic — HID reports, audio, video, control plane — is carried inside a **WireGuard VPN mesh** that overlays whatever physical network is present.

```
Physical network (LAN, WiFi, internet, 4G, VPN — anything)
        │
        │  WireGuard tunnel (UDP, port 51820)
        │  Curve25519 key exchange
        │  ChaCha20-Poly1305 encryption
        │
  Ozma virtual network  (10.200.0.0/16)
        │
   All existing protocols run here, unchanged
   (HID :7331, VBAN :6980, REST :7380, etc.)
```

### Virtual Network Addressing

| Range | Role |
|---|---|
| `10.200.0.1` | Controller |
| `10.200.1.0/24` | Hardware Compute Nodes |
| `10.200.2.0/24` | Room Mic devices |
| `10.200.3.0/24` | Soft Nodes |
| `10.200.4.0/24` | Virtual Nodes |
| `10.200.5.0/24` | Camera Nodes |
| `10.200.100.0/24` | Relay servers |
| `10.201.0.0/24` | Controller-to-controller peering overlay |
| `10.202.0.0/16` | Mobile app clients (Android + iOS) |

Addresses are assigned by the Controller during enrollment and are stable for the lifetime of the device registration.

Mobile clients occupy a distinct `/16` (`10.202.0.0/16`) that is explicitly **excluded** from the WireGuard bypass check. Requests arriving from mobile addresses are never treated as trusted mesh nodes — they must authenticate via mTLS or JWT regardless of network path.

### Deployment Modes

**Mode 1: Isolated LAN (no internet)**
- No relay server. WireGuard runs on the LAN.
- mDNS works because all devices are on the same physical subnet.

**Mode 2: Direct Internet**
- Controller is internet-reachable on UDP 51820.
- Nodes connect by WireGuard to the Controller's public endpoint.
- REST API is only reachable inside the WireGuard overlay — not exposed on the public IP.

**Mode 3: Relay (Ozma Connect)**
- Both Controller and nodes peer with a relay server.
- The relay is a WireGuard L3 forwarder — it does **not** decrypt traffic.
- The relay coordinator authenticates peers using their registered public keys.
- The coordinator protocol is an open specification. Self-hosting is supported.

---

## HID Transport Encryption (Fail-Closed)

Input reaches a node over the legacy UDP HID path only inside an authenticated
`SessionState` established by `controller/session.py` (X25519 + Ed25519 identity
binding → HKDF-SHA-256 → XChaCha20-Poly1305). The hybrid QUIC/WebTransport path
is the target transport; the legacy UDP envelope is only for
controller-compatible nodes and has the same mandatory session gate.

- If there is no `SessionManager`, no active node, or no session for that node,
  `controller/hid.py` drops the event. It never falls back to `type || payload`
  plaintext.
- Session setup uses the authenticated HTTP `/session/init` handshake.
  Keystrokes are never used to bootstrap a session.
- Dropped events are counted (`HIDForwarder.status()` exposes
  `encrypted_session_required`, `dropped_unauthenticated`, `last_drop_reason`)
  and logged at most once every 10 seconds. Logs contain node IDs and counts,
  never keystroke data.
- `controller/transport.py` requires PyNaCl for key generation, Ed25519
  signing/verification and XChaCha20-Poly1305 encrypt/decrypt. Missing PyNaCl
  raises `CryptoConfigError` at `SessionManager` startup, so the controller does
  not start degraded.
- `OZMA_ALLOW_INSECURE_TRANSPORT` and the HMAC-only unencrypted mode have been
  removed. There is no plaintext or authenticated-but-unencrypted fallback.

## Device Assurance Levels

Every Ozma endpoint — hardware node, desktop agent, mobile app — is assigned a **device assurance level** at enrollment based on the hardware security capabilities it can demonstrate. This level is stored in the controller's device registry, surfaced in the admin UI, and can be used as a policy gate.

| Level | Name | What it means |
|---|---|---|
| **3** | Hardware-attested | Key generated inside hardware security module; external attestation quote cryptographically verified by controller |
| **2** | Hardware-bound | Key in hardware security module; hardware-bound but no external attestation quote available |
| **1** | Software-protected | Key protected by OS credential store (encrypted at rest, requires OS auth to access) |
| **0** | Software-only | Key in filesystem; protected only by file permissions |

Level 0 is the fallback for hardware that has no security module (containers, old SBCs, embedded targets). Admin approval remains the primary gate at all levels; assurance level provides visibility and enables policy-based restrictions.

### Attestation by Device Type

#### Hardware Nodes (SBCs / MCUs)

SBCs used as compute or camera nodes typically lack a dedicated TPM. Key storage tiers:

| Platform | Key storage | Assurance level |
|---|---|---|
| Any SBC + ATECC608A or SE050 (i2c secure element, ~$1 BOM) | Hardware secure element; key non-extractable | 3 (with attestation certificate) |
| SBC with eFuse-locked boot (U-Boot secure boot, signed firmware) | Flash-protected; firmware chain verified | 1 + firmware attestation flag |
| SBC without secure element | Protected flash partition | 1 |
| Microcontroller (Teensy, RP2040) | Flash (no hardware protection) | 0 |

At enrollment, nodes provide:
- `hw_serial` — manufacturer hardware serial (MAC-derived or SoC ID where available). Weak signal, spoofable, but logged.
- `fw_signature` — Ed25519 signature over firmware image. Verified against the OTA signing key. Proves the firmware has not been tampered with.
- `secure_element_cert` — (future) X.509 certificate from a hardware secure element (ATECC608A / SE050) proving the WireGuard private key lives in hardware.

#### Desktop Agents (Windows, macOS, Linux)

Desktop agents detect available hardware security on first run and generate their identity keypair accordingly.

**Windows:**
- If TPM 2.0 is available: generate the agent keypair inside the TPM using the Windows CNG `NCrypt` API (`NCRYPT_TPM_PAD_PSS_IGNORE_SALT`). At enrollment, provide a **TPM attestation quote** — a `TPM2_Quote` over the PCR values and agent public key, signed by the TPM's Endorsement Key. The controller verifies the EK certificate chain (from the TPM manufacturer CA) and the quote. This proves the key is hardware-bound and the device's boot state at enrollment time. **Assurance level 3.**
- If no TPM (old hardware, VMs without vTPM): generate key encrypted with Windows DPAPI (`CryptProtectData`). Key is protected by the user's Windows credential and cannot easily be extracted by another user or offline. **Assurance level 1.**

**macOS:**
- Apple Silicon (M1/M2/M3) and Intel Macs with T2 chip: generate keypair in the **Secure Enclave** using `SecKeyCreateRandomKey` with `kSecAttrTokenIDSecureEnclave`. On macOS 14 (Sonoma)+, request **Managed Device Attestation** via the ACME protocol — the Secure Enclave signs an attestation statement that the key is hardware-bound, signed by Apple's attestation CA. The controller verifies the Apple attestation chain. **Assurance level 3 (macOS 14+) or 2 (earlier macOS with Secure Enclave but no ACME).**
- Intel Macs without T2: generate keypair in the macOS Keychain without hardware backing. **Assurance level 1.**

**Linux:**
- If TPM 2.0 is detected (via `tpm2-tools`): generate agent keypair under TPM control. Provide a TPM attestation quote at enrollment as for Windows. **Assurance level 3.**
- If no TPM but Linux kernel keyring available: store key in kernel keyring (protected by login credential). **Assurance level 1.**
- In containers or VMs without vTPM: plaintext key, file permission protected only. **Assurance level 0.** vTPM support in Proxmox and Hyper-V elevates this to level 3 when enabled.

#### Mobile (Android / iOS)

See the [Mobile Client Authentication](#mobile-client-authentication) section. Short summary:
- Android Key Attestation + Play Integrity → **level 3** (StrongBox) or **level 2** (TEE-backed, no StrongBox)
- iOS App Attest (Secure Enclave) → **level 3**
- Software-backed fallback → **level 1**

---

## Enrollment

Enrollment adds a new device's public key to the Controller's authorized peer list and provides the device with the WireGuard configuration needed to join the mesh. All device types — hardware nodes, desktop agents, and mobile clients — use the same enrollment endpoint with type-specific attestation fields.

### Enrollment Request

`POST http://<controller>:7380/api/v1/enroll`

```json
{
  "public_key": "<base64-encoded Curve25519 public key>",
  "device_type": "node",
  "hw": "milkv-duo-s",
  "fw": "0.2.0",
  "caps": ["hid", "audio"],
  "fingerprint": "wK3fP2aX",
  "attestation": {
    "type": "fw_signed",
    "fw_signature": "<base64 Ed25519 signature over firmware image>",
    "hw_serial": "CV1800B-a3f29b1c"
  }
}
```

The `attestation` object is type-specific:

| Device type | `attestation.type` | Attestation payload |
|---|---|---|
| Hardware node (no secure element) | `fw_signed` | `fw_signature` (Ed25519 over firmware), `hw_serial` |
| Hardware node (with secure element) | `secure_element` | `se_cert` (X.509 cert from ATECC608A/SE050), `hw_serial` |
| Windows agent (TPM 2.0) | `tpm2_quote` | `ek_cert` (EK certificate chain), `quote` (TPM2_Quote), `quote_sig` |
| Windows agent (no TPM) | `dpapi_protected` | `os_version`, `hw_serial` |
| macOS agent (ACME, macOS 14+) | `managed_device_attest` | `acme_cert_chain` (Apple attestation CA chain), `hw_serial` |
| macOS agent (Secure Enclave, pre-14) | `secure_enclave` | `hw_serial` |
| macOS agent (no T2/SE) | `keychain_protected` | `os_version`, `hw_serial` |
| Linux agent (TPM 2.0) | `tpm2_quote` | `ek_cert`, `quote`, `quote_sig` |
| Linux agent (no TPM) | `software_protected` | `os_version` |
| Mobile Android | `android_key_attest` | `key_attestation_chain`, `play_integrity_token` |
| Mobile iOS | `app_attest` | `app_attest_statement`, `receipt` |

Missing or absent `attestation` fields are accepted but logged. The resulting assurance level is recorded in the device registry and reflected in the admin UI.

### Approval

- The Controller places the request in a **pending** queue with the resolved assurance level displayed.
- An admin approves or rejects via the web UI or REST API.
- On approval, the Controller assigns a stable virtual IP and adds the device as a WireGuard peer.

### Enrollment Response (200 OK)

```json
{
  "status": "approved",
  "assigned_ip": "10.200.1.12/16",
  "controller_public_key": "<base64>",
  "controller_endpoint": "203.0.113.5:51820",
  "relay_endpoint": "relay1.ozma.io:51820",
  "relay_public_key": "<base64>",
  "assurance_level": 3
}
```

### Assurance Level Policy

Admins can configure minimum assurance level requirements per resource:

- **Minimum enrollment level**: devices below this level are rejected at enrollment (not just flagged). Default: 0 (accept all, flag in UI).
- **Minimum level for write access**: devices below this level get `read` scope only. Useful for enforcing that mutating operations (scenario switches, HID, power control) require at minimum a software-protected key.
- **Minimum level for admin scope**: default: 1. Prevents zero-protection devices from performing admin operations.

These policies are configurable per controller via `PUT /api/v1/security/assurance-policy`.

### Revocation

`DELETE /api/v1/nodes/{id}` removes the device's public key from the WireGuard peer list. The device is immediately unable to establish a tunnel. For mobile clients, additionally adds the mTLS certificate serial to the revocation blocklist (see [Mobile Client Authentication](#mobile-client-authentication)).

---

### Mesh QUIC certificate trust

Mesh QUIC uses TLS 1.3 with mandatory mutual certificates. Two trust modes are
explicit: controller-issued `mesh-ca:<fingerprint>` or `self-signed-pin`.
There is no unauthenticated listener/client mode.

- **Issuance requires a one-time token.** The controller signs a CSR only with
  an operator-provisioned token bound to one node id and the CSR SPKI SHA-256.
  Tokens are single use, expire, and are stored digest-only (`0600`). The
  persistent node bearer token (from registration or `--api-token`) authorises
  revocation-feed and TURN reads but never certificate issuance. Nodes pass the
  token via `--mesh-enrollment-token`/`OZMA_MESH_ENROLLMENT_TOKEN` or a `0600`
  `--mesh-enrollment-token-file`; without one they do not create a CSR or request
  a certificate. Re-enrollment/rotation needs a fresh token bound to the new CSR
  key; a consumed token cannot be reused.
- **Session resumption is disabled.** Mesh client configs use
  `Resumption::disabled()` and servers set `send_tls13_tickets = 0`; QUIC early
  data is also disabled. Every connection performs a full handshake and checks
  the peer leaf certificate against the current revocation set, so a cached
  ticket cannot outlive a revocation.
- **Revocations are active.** A signed feed is verified against every trusted
  CA in the rotation chain, merged additively (fingerprints globally, serials
  scoped to the signing CA), and checked for replay/future/stale windows. The
  last applied `issued_at` per CA key id is persisted `0600`; an older valid feed
  cannot erase a revocation. Applying a feed closes any active link whose peer
  certificate is revoked.
- **Rotation overlap is time-bounded.** The `previous_ca_not_after` deadline is
  enforced inside the TLS verifier on every handshake, not only when the
  identity loads. After the overlap a listener stops trusting old-CA leaves
  without a restart.

## Mobile Client Authentication

The Ozma app (Android + iOS) authenticates to controller services without a system-wide VPN. This is required because a system-wide VPN disrupts Android Auto and CarPlay.

### Architecture

Two complementary mechanisms work together:

**WireGuard split tunnel** — the app runs a WireGuard tunnel restricted to Ozma service traffic. All other device traffic (including Android Auto / CarPlay) uses the default network path.

- **Android**: per-app tunnel using `VpnService`. Android Auto (`com.google.android.projection.gearhead`) is explicitly excluded via `addDisallowedApplication()`. All other installed apps can be added as needed.
- **iOS**: route-based tunnel using `NEPacketTunnelProvider` (requires the Network Extension entitlement from Apple). Allowed IPs are scoped to Ozma service address ranges. CarPlay traffic never matches the tunnel routes and is unaffected.

**mTLS client certificates** — the Ozma app presents a hardware-backed client certificate on every HTTPS connection to first-party services. Third-party apps (Jellyfin, Immich, etc.) are protected by WireGuard only and do not use mTLS.

### Certificate Authority Separation

Mobile client certificates are signed by a dedicated **Mobile Client CA** — a separate intermediate CA derived from the controller's root, distinct from the Mesh CA used for node identities. This separation ensures:

- A compromised Mesh CA cannot forge mobile client credentials
- A compromised Mobile Client CA cannot forge node identities
- Revocation lists and cert stores for each trust domain remain independent

The Mobile Client CA certificate/key pair and the mobile device/revocation
ledger are persisted in the controller state directory (`OZMA_MOBILE_STATE_DIR`,
default `<controller>/mobile_state`) as `mobile-ca.cert.pem`,
`mobile-ca.key.pem`, and `mobile-enrollment-state.json`. The directory is
`0700`; every file is `0600`. On restart the pair and ledger are loaded, not
regenerated. A partial, malformed, mismatched, or foreign-CA state file raises a
typed `mobile_ca_*`/`mobile_state_*` error and stops the feature rather than
silently resetting the CA (which would invalidate every enrolled device).

### Hardware-Backed Key Storage

| Platform | Mechanism | Key types supported | Extractable? |
|---|---|---|---|
| Android (StrongBox) | Dedicated secure element (Titan M, NXP SE050) | P-256, RSA | No |
| Android (TEE-backed) | ARM TrustZone in main SoC | P-256, RSA, X25519 (API 31+) | No |
| Android (software) | Android userspace | All | Yes (if rooted) |
| iOS (Secure Enclave) | Dedicated secure element, all iPhone 5s+ | P-256 only | No |

**mTLS keypair**: generated natively in Keystore / Secure Enclave (P-256 / ECDSA). Private key is non-extractable on all hardware-backed tiers.

**WireGuard keypair**: uses X25519. On Android 12+ (API 31), this can be generated directly in Keystore. On older Android and all iOS, generate the keypair in software and encrypt it with a hardware-backed AES-256-GCM key that lives in Keystore / Secure Enclave — the WireGuard private key never touches disk unencrypted, and decryption requires device authentication.

The key backing tier is recorded at enrollment and surfaced in the admin UI per device.

### Enrollment Flow

Enrollment provisions both credentials in a single step:

1. Admin generates an enrollment QR code from the controller dashboard. The QR encodes:
   ```
   ozma-enroll://v1/<token>/<controller_fingerprint>/<endpoint>
   ```
   The token is **single-use**, **160-bit entropy** (`secrets.token_bytes(20)`), and expires after **10 minutes**. The controller fingerprint allows the app to verify the enrollment response before trusting it.

2. User scans QR in the Ozma app. The app:
   - Generates a WireGuard keypair (X25519) and an mTLS keypair (P-256) in hardware-backed storage
   - Requests **Android Key Attestation** (or **App Attest** on iOS) on the mTLS keypair — proof that the key was generated on a real device inside hardware-backed storage
   - Sends `POST /api/v1/mobile/enroll` with both public keys, the enrollment token, and the attestation token

3. Controller validates:
   - Enrollment token is valid, unused, and not expired (marks it consumed immediately)
   - Attestation token through a server-side verifier, when one is configured
   - The CSR/public key is P-256 and (for a CSR) the PKCS#10 signature is valid

   Client-supplied `key_attestation`, `play_integrity_verdict`, or `verified`
   flags are **not** evidence and are ignored. Without a configured verifier the
   enrollment is recorded as `unverified` with the reason
   `attestation_verifier_not_configured`.

4. Controller responds with:
   - WireGuard peer config (controller public key, allowed IPs, endpoint)
   - Signed mTLS certificate (P-256, 30-day lifetime, `CN=<user_id>:<device_id>`)
   - Assigned IP in `10.202.0.0/16`

5. App activates the WireGuard tunnel and stores the mTLS cert. The enrollment QR is now invalid.

#### Mobile enrollment wire contract

The Android client sends `wg_public_key`, `mtls_public_key_pem` (or
`csr_pem`), `device_name`, `platform`, `key_backing_tier`, and
`attestation_token`. The controller returns:

```json
{
  "device_id": "8d2f...",
  "assigned_ip": "10.202.0.2",
  "cert_serial": "4f3c2b1a09",
  "expires_at": 1790000000.0,
  "mtls_certificate_pem": "-----BEGIN CERTIFICATE-----\n...",
  "ca_certificate_pem": "-----BEGIN CERTIFICATE-----\n...",
  "wireguard": {
    "assigned_ip": "10.202.0.2/32",
    "controller_public_key": "<base64>",
    "endpoint": "controller.ozma.local:51820",
    "allowed_ips": ["10.202.0.0/16"]
  }
}
```

`expires_at` is Unix seconds (the controller emits a float); the Android
client also accepts an RFC 3339 timestamp and converts it to epoch
milliseconds. Older responses using `client_certificate_pem` and
`expires_at_epoch_ms` are still parsed, but only when the corresponding new
field is absent. If both current and legacy fields are present with different
values, or if the certificate/expiry field names are missing, parsing fails
with a typed `EnrollmentResponseException`.

Before persisting anything, the client:

- parses `mtls_certificate_pem` and checks its public key against the submitted
  enrollment key or the renewal CSR key;
- requires `ca_certificate_pem` to contain a CA certificate and verifies the
  leaf's signature and issuer against it;
- checks `cert_serial` against the certificate serial;
- checks `expires_at` against the certificate `notAfter` (5-minute tolerance).

Only then are the leaf, CA, serial, and expiry persisted together. Any
mismatch surfaces as a typed error code and leaves the previous identity
intact.

### Certificate Lifecycle

- **Lifetime**: 30 days
- **Renewal**: background task begins renewal at day 15. Uses `WorkManager` (Android) or `BGTaskScheduler` (iOS) with `RequiresNetworkConnectivity`. Exponential backoff on failure.
- **Expiry warnings**: in-app notification at 7 days remaining; persistent notification at 3 days; access degraded at expiry
- **Renewal authentication**: the renewal request (`POST /api/v1/mobile/renew`) is authenticated by the existing mTLS certificate **and** a proof-of-possession signature from that certificate's private key. The request carries a fresh PKCS#10 CSR and a `renew_proof`:

  ```json
  {
    "csr_pem": "-----BEGIN CERTIFICATE REQUEST-----...",
    "renew_proof": {
      "signature": "base64 ECDSA P-256/SHA-256",
      "timestamp": 1700000000,
      "expires_at": 1700000300
    }
  }
  ```

  The signature covers the domain-separated, newline-delimited payload
  `ozma-mobile-renew-proof-v1` plus the old certificate SHA-256 fingerprint,
  the new CSR SPKI SHA-256, the certificate's user/device ids, the timestamp,
  and the expiry. Proofs older than 5 minutes, expired proofs, proofs with a
  lifetime over 10 minutes, and reused signatures are rejected. A CSR whose key
  equals the current certificate key is rejected as a no-op. The old serial is
  revoked only after the replacement certificate has been issued.

  **One-time proof and key rotation (Android).** Each renewal generates a fresh
  P-256 keypair and PKCS#10 CSR in AndroidKeyStore under the inactive alias.
  The proof is signed once by the current certificate key; the controller
  records the signature digest and rejects replays. The app keeps the old key
  active and the local certificate unchanged until the response has been parsed,
  the new leaf's public key has been matched to the CSR, and the new leaf + CA
  have been committed together. Only then does it switch the active alias and
  delete the old key. A typed `renew_proof_*` or `renew_key_unchanged` rejection
  is surfaced to the user and leaves the old identity usable; the temporary new
  key is discarded.


### Attestation

| Mechanism | Platform | What it proves | When checked |
|---|---|---|---|
| Android Key Attestation | Android | mTLS private key is hardware-backed, generated on this device | At enrollment (server-side verifier) |
| App Attest | iOS | mTLS key was generated inside this device's Secure Enclave by your genuine app | At enrollment (server-side verifier) |
| Play Integrity | Android | Device passes basic Android CDD integrity checks; app is genuine | At enrollment (server-side verifier; client verdict JSON ignored) |

Attestation is recorded in the enrollment record and surfaced in the admin UI. Failed or missing attestation logs a security event but does not hard-reject enrollment by default. Admins can enable `require_device_integrity` policy to gate enrollment on passing attestation; with the policy on, enrollment fails closed (`403 integrity_required`) until a verifier is configured and accepts the token.

**Verifier integration (external step).** The controller exposes an
`AttestationVerifier` protocol with a single
`verify(token, platform, key_backing_tier, user_id, device_id) -> bool` method.
The production implementation must call Google Play Integrity / the Android Key
Attestation chain verifier / Apple App Attest and return `True` only after
validating signatures, nonce binding, package/bundle id, and the requested
device-integrity verdicts. Until that adapter is installed, tokens are recorded
as `unverified` and `require_device_integrity` denies enrollment.


### Device Management

```
GET    /api/v1/mobile/devices              — list enrolled devices for current user (admin: all users)
GET    /api/v1/mobile/devices/{id}         — device detail: user, enrollment time, last seen, attestation, key backing tier
DELETE /api/v1/mobile/devices/{id}         — revoke (user: own devices; admin: any)
POST   /api/v1/mobile/enroll              — enrollment (QR token required; unauthenticated)
POST   /api/v1/mobile/renew               — cert renewal (mTLS-authenticated)
```

**Client certificate source.** The controller accepts the mTLS client
certificate only from the verified ASGI TLS extension
(`scope["extensions"]["tls"]["client_cert"]`), a server-side `ssl_object` /
`transport.get_extra_info("peercert")`, or middleware-set
`request.state.mtls_cert_pem`. `X-Client-Cert` / `X-SSL-Client-Cert` headers are
ignored by default. They are accepted only when the TCP peer address matches an
explicit CIDR in `OZMA_TRUST_CLIENT_CERT_PROXY` (comma-separated, e.g.
`10.0.0.0/8,127.0.0.1/32`); a header from any other peer is rejected with
`401 untrusted_client_cert_source`. Do not enable this behind a proxy that does
not strip client-supplied versions of those headers.

**Revocation** is immediate on `DELETE`:
1. WireGuard peer removed — new handshakes fail within seconds
2. mTLS certificate serial added to blocklist — rejected on next connection (TLS session resumption is disabled for mTLS-authenticated connections)
3. Any active relay sessions for the device are dropped

**Per-user device limit**: default 10 enrolled devices. Enrollment beyond the limit requires revoking an existing device. Configurable by admin.

**Last-seen tracking**: the controller records the timestamp of the last successful mTLS authentication per device. Devices inactive for 30+ days are flagged for review in the admin UI.

### TLS Session Security

TLS session resumption is **disabled** for connections requiring mTLS client certificates. This ensures the revocation blocklist is checked on every connection, not just on initial handshake. A revoked certificate is rejected immediately on the next request regardless of any prior session state.

---

## Control Plane Authentication

### Device Clients (Nodes → Controller)

Node-to-Controller requests are authenticated by the WireGuard peer identity alone. The Controller looks up the source WireGuard IP to determine which node is making the request. No additional token required.

### Session tokens

Native session admission uses a short-lived HMAC-SHA-256 token in the first
`Hello`; see [protocols.md](protocols.md#session-tokens) for the wire form and
claim table. The security-relevant checks are:

- **Exact policy.** `iss`, `aud`, and `purpose` must equal the verifier's
  configured values. The default policy is `ozma` / `ozma-node` /
  `session.media`. Blank, missing, unknown, or wrong values are typed
  `token.invalid`.
- **Key id and rotation.** The verifier trusts a set of `{kid -> secret}` and
  requires the token's `kid` to be present. Introduce a new key at the
  verifier, switch the issuer, overlap for the longest token TTL plus clock
  skew, then retire the old key. A retired or unknown `kid` is rejected.
- **Node/session/client binding.** The node media path verifies the token for
  its own `node_id`, requires the token's `session_id` to match the `Hello`,
  and requires the token's `client_id` to match the session owner. The client
  identity is taken from the signed claims, never from a value beside the
  token.
- **Expiry and replay.** Expiry is exclusive at `expires_at`; `issued_at` may
  be at most the configured clock skew in the future. The node enables a
  bounded replay cache (3600 s TTL, 4096 entries) so a nonce is accepted once.
  The cache is best-effort across eviction and restarts, so token TTLs stay
  short; stateless verifiers rely on TTL alone.
- **Cutover.** `st2-hs256` and the old profile-less envelope are rejected. The
  cutover has no dual-read window: re-issue tokens as `st3-hs256`, and expect
  clients that cached an offer across the upgrade to fetch a new one.

### Human / Application Clients (Web UI, CLI, third-party)

Requests from browsers and tools require a **bearer token** (JWT signed with the controller's dedicated Ed25519 JWT key, not the mesh identity or mesh CA key).

- `POST /api/v1/auth/token` with `{ "password": "..." }` returns a signed JWT.
- Default expiry: 24 hours. Configurable.
- Tokens are scoped: `read`, `write`, `admin`.
- All REST endpoints except `/api/v1/enroll` and `/api/v1/auth/token` require a valid token when accessed from outside the WireGuard network.
- WebSocket connections authenticate via `?token=<jwt>` query parameter.

### Node Machine Class

Each node has a `machine_class` that determines its security behaviour:

| Class | Description | Agent default | Consent | Privacy mode |
|-------|-------------|--------------|---------|--------------|
| `workstation` | Someone may be sitting here | mutating = notify, read = auto | Available (opt-in) | Available |
| `server` | Headless / unattended | all = auto | Never | No-op |
| `kiosk` | Has display, no operator | all = auto | Never | No-op |

Set via `PUT /api/v1/nodes/{id}/machine_class` or during node registration.

### AI Agent Action Approval

AI agents interact with machines via the `ozma_control` MCP tool. Each action has a configurable approval mode:

- **auto**: execute immediately (default for read-only actions; default for all actions on server/kiosk nodes)
- **notify**: execute immediately, fire a WebSocket event and notification (default for mutating actions on workstation nodes)
- **approve**: queue the action and wait for human approval via `POST /api/v1/agent/{action_id}/approve` before executing

Per-action overrides via `PUT /api/v1/agent/config` take precedence over machine class defaults.

### Remote Desktop Consent

Remote desktop sessions (`/api/v1/remote/{node_id}/ws`) are protected by JWT auth. For workstation nodes in multi-user or helpdesk deployments, an additional consent flow can be enabled:

- Session enters `PENDING` state, fires a `remote_desktop.consent_request` event
- Local operator approves or rejects via `POST /api/v1/remote/{session_id}/approve`
- If no response within 60 seconds, the session is denied

Server and kiosk nodes **never** require consent — there's no one to ask. Workstation consent is off by default and must be explicitly enabled.

**Privacy mode**: when enabled, blanks the target machine's physical display via DDC/CI during the remote session. Only meaningful for workstation nodes.

### Audit Logging

All control plane actions are recorded in a tamper-evident hashchained audit log (enabled by default). Events include: authentication attempts, remote desktop sessions, agent actions, scenario switches, power operations.

**Chain format and verification.** Daily JSONL files use entry format v2: every persisted field — version, algorithm, timestamp, type, source, severity, data and `prev_hash` — is serialized as canonical JSON and hashed with the full 256-bit SHA-256 (or HMAC-SHA-256 in keyed mode). A per-file sidecar (`audit-YYYYMMDD.head.json`) records the head hash, byte size, entry count, keying mode and keyed boundary. Restarts reload the last hash and append to the same file; only a new daily file starts at the explicit `genesis` anchor. Verification walks the entire file from entry zero, checks every link, and compares the file's size, entry count and head with the sidecar. Prefix and tail truncation, field tampering, and re-chaining that changes the persisted head are rejected. Logger startup fails closed if the existing daily chain does not verify.

**Permissions and durability.** The audit directory is mode `0700`; logs and head state are mode `0600`. Each record is written with one `O_APPEND` write followed by `fsync`, and state updates use write-temp/`fsync`/`os.replace`. One writer per audit directory is supported.

**Keyed mode.** Set `OZMA_AUDIT_HMAC_KEY_FILE` to a regular file containing at least 32 raw key bytes with no group/other access (mode `0600` or stricter). Keyed entries use `alg=hmac-sha256`; the head sidecar is itself HMAC-authenticated and records the index where keying began. A missing or wrong key fails closed, and an entry cannot silently fall back to unkeyed SHA-256 after the keyed boundary. Enabling the key upgrades an existing unkeyed chain at a recorded boundary.

Without that variable the chain remains unkeyed SHA-256 only. In that mode a writer with access to the log and its head state can re-chain it, so verification and `AuditLogger.status()` explicitly report `keyed: false` and an unkeyed warning rather than implying authenticity.

**Legacy files.** Format v1 files (32-hex truncated SHA-256, `severity` and `prev_hash` omitted from the preimage) remain verifiable and are reported as `legacy: true`. Their historical restart points that reset to `genesis` are recognised. Only the fields v1 actually hashed are authenticated; v1 `severity` tampering and tail truncation of a v1 file without a sidecar cannot be detected.

**Residual limitations.** HMAC mode protects in-place modification, algorithm downgrade, truncation relative to the keyed head state, and re-chaining without the key. It cannot detect a writer deleting or replacing the entire log plus head state and substituting a self-consistent legacy file: local files cannot anchor their own history. Ship logs and verification results to an append-only remote/SIEM target when that threat matters. Key rotation is not implemented; changing the key makes existing keyed head states unverifiable until explicitly migrated. Unkeyed chains do not authenticate a publisher and should not be used where file-writer tampering is in scope.

---

## Multi-User Authentication

### User Model

Users are the identity layer above controllers. The controller supports multiple local user accounts with role-based access:

| Role | Scopes | Description |
|------|--------|-------------|
| `owner` | read, write, admin | Full access — creates/deletes users, manages sharing, configures IdP |
| `member` | read, write | Can use the system, register services, create shares |
| `guest` | read | View-only access |

User passwords are hashed with Argon2id (primary) or PBKDF2-SHA256 with 600k iterations (fallback). Password comparison uses constant-time `hmac.compare_digest()`.

### Identity Provider (IdP)

The controller can run a built-in OIDC-compatible identity provider:

- **Password + social login** (Google, Apple, GitHub via OAuth2)
- **Enterprise federation** with AD/Entra/LDAP
- **Session cookies**: httponly, SameSite=lax, secure flag when HTTPS
- **Per-user session caps**: max 50 sessions per user, 10k globally, with LRU eviction
- **Open redirect protection**: `redirect_to` parameters validated as relative paths only
- **XSS protection**: all user-controlled values HTML-escaped in rendered pages

The IdP coexists with the existing device auth model:
- Auth disabled (default): open API, no sessions
- Auth enabled, IdP disabled: single-admin password + JWT
- Auth enabled, IdP enabled: full multi-user with social login; password + JWT still works for API clients

### JWT Token Model

JWTs and OIDC `id_token`s are signed with a dedicated Ed25519 key,
`controller/state/controller-jwt.key` (override with `OZMA_JWT_KEY_FILE`).
It is separate from the mesh CA certificate key and the mesh controller
identity key used by session establishment. Multi-user tokens include the user
UUID as the `sub` claim. Legacy tokens use `sub: "admin"` for backward
compatibility.

The key is generated on first use, wrapped with AES-256-GCM under the
controller master key (see [Controller Key Management](#controller-key-management-and-at-rest-protection)),
and never logged. Deployments upgrading from the shared-key scheme generate a
new JWT key on first start; tokens signed with the old mesh identity key stop
verifying and clients must authenticate again. This is logged at startup. A
raw 32-byte Ed25519 seed or 64-byte libsodium secret key may also be
provisioned through `OZMA_JWT_KEY_FILE`; the file must be regular, mode
`0600`, and not a symlink.

---

## Service Proxy Security

### SSRF Protection

The service proxy validates target hosts against a blocklist of dangerous IP ranges:

- `169.254.0.0/16` (link-local — cloud metadata endpoints)
- `0.0.0.0/8`, `240.0.0.0/4`, `255.255.255.255/32` (reserved/broadcast)
- `224.0.0.0/4` (multicast)
- IPv6 loopback, link-local, ULA

Private RFC1918 ranges (`10.x`, `172.16-31.x`, `192.168.x`) are allowed because those are legitimate LAN services.

Subdomains are validated against a strict regex (`^[a-z0-9][a-z0-9-]{0,61}[a-z0-9]?$`) and a reserved name blocklist (`api`, `auth`, `admin`, `www`, etc.).

### Header Isolation

The reverse proxy strips sensitive headers before forwarding to backend services:

- `Authorization` (prevents JWT leakage to backends)
- `Cookie` (prevents IdP session leakage)
- Existing `X-Forwarded-*` headers (prevents spoofing)

Only safe headers are forwarded. `X-Forwarded-For/Proto/Host` are set from trusted request properties.

### TLS Certificate Management

- Controller generates TLS private key locally — it **never** leaves the controller
- Wildcard certificate (`*.user.c.ozma.dev`) obtained via DNS-01 challenge
- Connect provides DNS-01 coordination (sets `_acme-challenge` TXT record)
- Controller completes ACME exchange with Let's Encrypt directly
- Certificate and key stored at `controller/certs/` (backed up via Connect's encrypted backup)

---

## Sharing Security

### Access Control

- **Grant creation**: only the authenticated user can be the grantor (enforced server-side; body `grantor_user_id` is ignored)
- **Ownership**: the grantor must own or control the `resource_id` (`node` → `NodeInfo.owner_id`, `service` → `ServiceDefinition.owner_user_id`). Unknown resources fail closed; apps have no local owner metadata and require `admin` scope. Unowned legacy resources may be shared.
- **Grant viewing**: restricted to the grantor, grantee, or admin
- **Grant revocation**: restricted to the grantor or admin
- **Expiry**: grants can have an expiry timestamp; expired grants are inactive

### Cross-Controller Grant Tokens

Controller-to-controller proxy requests are authenticated with a
short-lived HMAC-SHA-256 capability token, not a bare grant ID header.

- Wire format: `ozg1.<base64url(payload)>.<base64url(mac)>`
- Version/profile: `ver: 1`, `profile: "ozma-share-grant-v1"`
- Bound claims: `grant_id`, grantor/grantee user IDs, `resource_type`, `resource_id`, `aud` (peer controller ID), `iat`, `exp`, `scope`, `jti`, `iss`
- Default lifetime: 5 minutes (`TOKEN_DEFAULT_TTL`), hard ceiling 1 hour; cannot outlive the grant
- Verification: constant-time MAC comparison (`hmac.compare_digest`), plus expiry, audience, resource, grant-active, and claim-to-stored-grant binding checks
- Audience mismatch, tampering, a foreign controller key, expiry, or revocation all reject the token

The HMAC key is generated on first use as `shares.key` next to
`shares.json`, written atomically with `0600`. Deployments that share
grants across controllers must provision the same key on both sides (for
example through the WireGuard mesh bootstrap); without it, verification
fails closed. Tokens are accepted through `X-Ozma-Grant-Token` or
`Authorization: Bearer`. `/api/v1/shares/verify` validates a token;
`/api/v1/services/proxy/{resource_id}` requires a valid token for mesh
peer traffic. The legacy `X-Ozma-Grant-Id` header is gone.

For Connect relay sharing, Connect also issues its own JWT for the relay;
both the local grant token and the Connect token are validated before
proxying.

---

## External Publishing Security

- **Private mode** (default): requests authenticated via the user's IdP session
- **Public mode**: requires `admin` scope + explicit `confirm_public: true` to activate. Dashboard displays a warning.
- **Rate limiting**: configurable per-published service
- **Domain allowlisting**: optional email domain restrictions for private-mode access

---

## File Security

Sensitive files are written with restrictive permissions:

| File | Contains | Permissions |
|------|----------|-------------|
| `users.json` | Argon2id password hashes | `0600` |
| `connect_cache.json` | Connect JWT token | `0600` |
| `certs/` | TLS private keys | `0600` |
| `mesh_registry.json` | Mesh CA and controller identity private keys (AES-256-GCM) | `0600` (dir `0700`, atomic) |
| `state/controller-master.key` | Controller master key wrapping private keys | `0600` (dir `0700`) |
| `state/controller-jwt.key` | Dedicated JWT/OIDC Ed25519 signing key (AES-256-GCM) | `0600` (atomic) |
| `shares.json` | Share grants and peer controllers | `0600` (dir `0700`, atomic) |
| `shares.key` | Share grant token HMAC key | `0600` |
| `recording_data/policies.json` | Camera recording policies; backend credentials sealed | `0600` (atomic) |
| `recording_data/recording_credentials.key` | AES-256-GCM key for backend credentials | `0600` |
| `key_data/key.json` | Master-key blob (password/export/none) | `0600` |
| `key_data/blob_auth.key` | Controller blob-authentication key | `0600` |
| `key_data/unlock_state.json` | Failed-attempt / lockout state | `0600` |

---

## Controller Key Management and At-Rest Protection

The controller uses purpose-separated Ed25519 keys. A key is never shared
between two purposes:

| Purpose | Storage | Used for |
|---|---|---|
| `mesh-ca` | `mesh_registry.json` (`mesh_ca.private_key_enc`) | Signs node pairing certificates |
| `mesh-controller-id` | `mesh_registry.json` (`controller.private_key_enc`) | Controller identity and legacy session handshake signing |
| `jwt-signing` | `state/controller-jwt.key` | JWT and OIDC `id_token` signing |

`controller/key_at_rest.py` wraps each private key independently with
AES-256-GCM:

```
{"version": 1, "alg": "AES-256-GCM", "kdf": "raw" | "scrypt",
 "purpose": "<purpose>", "salt": "<base64>", "nonce": "<base64>",
 "ct": "<base64>"}
```

The purpose, KDF and salt are authenticated as associated data. Moving a
ciphertext to another purpose, tampering with it, or opening it with the wrong
master key raises a typed `KeyDecryptError`; the controller never regenerates
a key to recover.

**Master key sources.** Exactly one source is used:

1. `OZMA_CONTROLLER_KEY_PASSPHRASE_FILE` — an operator passphrase file
   (at least 16 bytes after trimming). Each envelope stores a 16-byte scrypt
   salt and derives a per-envelope AES key.
2. `OZMA_CONTROLLER_MASTER_KEY_FILE` — raw key material of at least 32 bytes.
   Exactly 32 bytes are used directly; longer material is HKDF-SHA-256
   condensed to 32 bytes.
3. Default: `state/controller-master.key`, generated from `os.urandom(32)` on
   first use and written atomically `0600` in a `0700` directory.

Setting both environment variables is a `MasterKeyConfigError`; there is no
silent precedence. A missing operator-configured file is a
`MasterKeyUnavailableError` and is never created. When an existing registry or
JWT envelope is loaded, a missing master key is also an error: the controller
does not generate a replacement that would make existing ciphertext
undecryptable.

**File handling.** Private files must be regular files (symlinks are rejected
by `lstat` and `O_NOFOLLOW`) and mode `0600` or stricter; group/other bits are
an `UnsafeKeyFileError`. Writes use a same-directory temp file opened
`O_NOFOLLOW` with mode 0600, `fsync`, `os.replace`, then a directory `fsync`.
`mesh_registry.json` is written atomically with mode `0600`, and its directory
is tightened to `0700`.

**Legacy migration.** Registries written before this format contain plaintext
`mesh_ca.private_key` / `controller.private_key` (or the old Argon2id
SecretBox CA field). Startup fails closed with
`PlaintextKeyMigrationRequired` until the operator backs up the registry and
sets `OZMA_CONTROLLER_ALLOW_PLAINTEXT_KEY_MIGRATION=1` for one start. For the
old passphrase-encrypted CA field, call `MeshCA.initialise(passphrase)` once.
The migration re-wraps both identities under the master key, removes the
legacy fields, and is idempotent; later starts need no flag. Applications that
embed `MeshCA` directly pass `MeshCA(..., allow_plaintext_migration=True)`.

**Rotation.** These keys are long-lived. Rotation tooling (dual-publish /
overlap / retire) is not implemented yet; replacing the master key requires
re-wrapping every envelope, and replacing the JWT key invalidates all issued
tokens. Plan rotation as an explicit operator workflow rather than deleting a
key file, which only produces typed load failures.

## Controller Master Key Store

`controller/key_store.py` holds the 32-byte master key that HKDF derives
mesh, footage, config and verification subkeys. The key is memory-only after
unlock; at rest only a password-wrapped, export-backed or ephemeral blob is
written.

**Blob format policy.** The on-disk/Connect blob is pinned to `version: 1`.
Unknown versions or methods are rejected. Before any KDF or AEAD work the
store validates every required field and its length: `hkdf_salt` 32 bytes,
verification and key nonces 12 bytes, `key_ct` 48 bytes, `verify_ct` 30 bytes,
`argon2_salt` 16 bytes, controller id ≤ 256 characters and all base64 fields
≤ 4096 characters. Blobs over 64 KiB are rejected unread. Argon2id parameters
read from disk or Connect must stay inside controller policy: `t` 2–10,
`m` 64 MiB–1 GiB, `p` 1–16, with `m ≥ 8p`. The calibration floor is 64 MiB.
This prevents a hostile blob from weakening the password KDF or exhausting
memory during unlock.

**Blob authentication.** Every blob written by the controller carries
`blob_mac`, an HMAC-SHA-256 over the canonical security fields (version,
method, controller id, HKDF salt, Argon2 parameters/salt, nonces and
ciphertexts) keyed by `blob_auth.key`. The auth key is random per controller
and never leaves local storage. A tampered file or a blob substituted by
Connect fails authentication and is rejected before unlock. MAC and
controller-id comparisons use `hmac.compare_digest()`.

Legacy unauthenticated blobs are rejected by default. Migration requires an
explicit operator decision: `KeyStore(..., allow_legacy=True)` for a local
file, or `POST /api/v1/keys/restore?allow_unauthenticated=true` for a Connect
blob. The flag never relaxes the version/method/Argon2/field policy; it only
permits an unauthenticated blob to be re-signed once with this controller's
auth key. `blob_auth.key` is not included in the Connect backup, so recovery
onto replacement hardware always needs that operator confirmation, or a
restored copy of the auth key.

**Brute-force lockout.** After 5 failed unlock attempts the store enters a
300-second lockout. Attempt count and lockout deadline are persisted in
`unlock_state.json` (mode 0600) and reloaded on restart, so a process restart
does not reset the counter. Stored attempts are clamped to the 5-attempt
maximum and a stored deadline is clamped to at most one lockout period, so a
tampered state file cannot cause an indefinite denial of service. A
successful unlock, or expiry of the lockout, clears the counter. Deleting the
state file resets the limit; this is local-tamper defence, not a substitute
for API rate limiting.

Blob and state writes are atomic: write to a same-directory `.tmp` opened
`O_NOFOLLOW` with mode 0600, `fsync`, `os.replace`, then `fsync` the directory.
Incomplete blobs (missing salt/nonce/ciphertext or method-specific fields) are
rejected before the write.

---

## Camera Recording Encryption

Camera recording is policy-driven (`controller/camera_recording.py`). Policies
with `encrypted: true` use an s3, nas or connect backend and fail closed: if
the footage key cannot be derived from the controller key store, the job or
upload aborts with a typed `CameraRecordingCryptoError`. A plaintext segment is
never uploaded and never given a normal `.mp4` object name under an encrypted
policy. Encrypted output is named `<segment>.mp4.enc`.

**Segment format.** Each segment is sealed with ChaCha20-Poly1305 using
`key_store.derive_subkey("footage")`:

```
profile || header_len (u32 BE) || header (canonical JSON)
        || nonce (12 bytes) || ciphertext + tag
```

The profile is `ozma:camera-segment:v2:chacha20poly1305:aad`. The authenticated
header binds a versioned domain plus the policy id, segment id, recording
timestamp and a non-secret key id (SHA-256 of the footage key, truncated).
That header is the AEAD associated data. Decryption with a different policy,
segment name, timestamp or key id is rejected, so a valid ciphertext cannot be
moved between segments even when the same footage key is reused. The helper
`_decrypt_segment(data, key, expected_identity)` requires the expected
identity and returns a typed `SegmentIntegrityError` on failure.

**Backend credentials.** S3 access key ids, secret access keys, session tokens
and other backend passwords/tokens are sealed individually with AES-256-GCM
under a dedicated `recording_data/recording_credentials.key` (mode `0600`,
refusing symlinks or group/world-readable modes). The key file is created
atomically on first use. `policies.json` therefore contains only
`ozma-camera-cred:v1:` envelopes; API responses continue to redact secrets.

Legacy `policies.json` files containing plaintext credentials are migrated
once on load, with a warning naming the affected policies. If the dedicated
key cannot be provisioned or validated, loading fails with
`CredentialMigrationRequiredError` instead of continuing with plaintext.
Operators upgrading from a plaintext build should back up `policies.json`,
start the controller with write access to the recording data directory, and
verify the file no longer contains the original secret before deleting the
backup. Re-provision credentials if the old key file was lost; sealed records
cannot be recovered.

---

## OTA Firmware Signing

All OTA paths are fail-closed. An artifact is never written to an inactive
partition unless both its SHA-256 digest and its signed release envelope verify
against a pinned public key. A missing key, missing signature, or malformed
signature is a rejection, not a warning.

### Controller A/B Updates

The controller appliance updates its A/B root partitions through
`controller/update_manager.py`. New releases use the versioned
`ozma-ota-v2` envelope produced by `controller/scripts/sign_release.py` or
the CI `sign-ota` job:

```json
{
  "payload": {
    "format": "ozma-ota-v2",
    "envelope_version": 2,
    "algorithm": "ed25519",
    "key_id": "ota-signing",
    "channel": "stable",
    "release_id": "ozma-controller-v1.2.0.whl",
    "version": "1.2.0",
    "sha256": "<64 lowercase hex>",
    "issued_at": 1760000000,
    "expires_at": 1760086400
  },
  "signature": "<base64>"
}
```

The signature covers `b"ozma-ota-v2\0" || suite_byte ||
canonical_json(payload)`. The canonical JSON is sorted so the signer and
verifier cannot drift on field order. The envelope binds the algorithm, key
id, channel, release id, version, artifact SHA-256 and validity window. Both
Ed25519 (`suite 1`) and FIPS 204 ML-DSA-65 (`suite 2`) profiles are supported;
the manager's configured profile and key id must match the envelope exactly.

At startup the controller loads `controller/ota_signing.pub` as a raw public
key and infers the profile from its length (32 bytes Ed25519, 1,952 bytes
ML-DSA-65). Missing or malformed keys, or an unavailable crypto backend,
disable the manager. `OZMA_OTA_SIGNING_KEY_ID` overrides the default
`ota-signing` key id. `check_for_update()` and `apply_update()` return typed
`disabled` failures and never contact the update server, download an artifact,
or run `dd` while disabled.

Before any download, `UpdateManager` verifies the envelope signature,
profile, key id, channel, release id/version, SHA-256 and issued/expiry window.
It rejects expired envelopes, envelopes issued more than five minutes in the
future, and version regression against the active slot (`rollback`). After the
download, SHA-256 is checked again against the signed digest.

**Dual-verify migration.** Raw `.sig` files over artifact bytes are legacy and
have no algorithm, domain, release or expiry binding. They are rejected unless
the deployment explicitly sets `OZMA_OTA_ALLOW_LEGACY_SIGNATURES=1`, and they
are only valid for an Ed25519 OTA key. New manifests must use `.sig.json` v2
envelopes. The verifier never retries a failed v2 envelope as legacy, and
never re-labels a legacy signature as v2.


### Device IR Artifacts

Device IR artifact format 2 uses ML-DSA-65 envelopes over a domain-separated
payload that binds the signature-profile suite byte, artifact version, runtime
ABI, device id, spec digest, signer key id and optional signing time. The node
verifies the artifact envelope in addition to the Ed25519 publisher update
envelope; external and assigned artifacts fail closed by default. Unsigned
artifacts are accepted only with the explicit development override, and version
1 artifacts are rejected with a typed legacy Ed25519 error rather than loaded as
unsigned. See `docs/device-ir-artifact-signing.md`.

### Firmware Manifest

Node firmware manifests keep their `firmware-manifest-v1` shape. A detached
`FirmwareManifestSignature` lives beside the canonical manifest and is
verified by `ozma-firmware-core` before payload digests are trusted:

```json
{
  "signature_version": 1,
  "signature_algorithm": "ml-dsa-65-v1",
  "key_id": "firmware-2026",
  "signature_hex": "<lowercase hex>"
}
```

The authenticated bytes are
`b"ozma.firmware.manifest-signature.v1" || 0x00 || suite_byte ||
u32be(key_id length) || key_id || canonical_manifest_json`. The manifest is
parsed as `FirmwareManifestV1` and re-serialized compactly first, so
whitespace/key-order changes do not alter the signature. Ed25519 and
ML-DSA-65 are supported through the shared `ozma-component` profile and
trust-store types. Verification accepts only an injected
`SigningTrustStore`; no trust root is read from the manifest itself.

The loader integration point is `FirmwareCore::from_manifest_json`: a loader
must call `verify_firmware_manifest_signature(manifest_json, signature,
trust)` before passing the same bytes and `FirmwarePayloads` to the core.
This branch does not change the manifest format or wire it into a platform
partition writer; the verification API and tests are the enforceable
contract for the loader to call.

The detached signature binds the canonical manifest content, the signature
suite and the trusted key id. A loader must verify it before accepting any
payload digest from that manifest.

### Node Verification Steps

1. Download the firmware manifest and payloads.
2. Verify the detached `FirmwareManifestSignature` with the injected trust
   store, and reject unknown/revoked/expired keys or a profile mismatch.
3. Recompute each payload digest and compare it with the canonical signed
   manifest.
4. If any check fails: discard the image, log the typed error, and do not
   write flash.
5. If all pass: write to the inactive partition, set the boot flag, reboot.

### Rollback

If the node fails to check in with the Controller within 5 minutes of rebooting into new firmware, the bootloader reverts to the previously-active partition.

---

## DNS Integrity Verification

DNS is a foundational component of almost every network operation. Compromised DNS
can redirect users to malicious sites even when every other security control is in
place. Ozma actively verifies that DNS is operating correctly and has not been
tampered with.

### Checks performed

| Check | What it detects | How |
|---|---|---|
| Resolver integrity | System resolver returns different IP than DoH reference | Compare getaddrinfo() vs Cloudflare/Google DoH for a stable domain |
| Transparent interception | ISP proxying port 53 without disclosure | Query `one.one.one.one` — system resolver must return Cloudflare's well-known IPs |
| NXDOMAIN hijacking | ISP returning a real IP for non-existent domains ("search assist") | Query an IANA-reserved `.invalid` TLD — must return NXDOMAIN |
| DNSSEC validation | Resolver validates signatures; forged records return SERVFAIL | Query known-valid and known-broken signed zones via DoH with validation enabled |
| DNS rebinding guard | Public name resolves to private/RFC-1918 address (SSRF / LAN pivot) | Every proxy request's resolved IP is checked before forwarding; non-allowlisted private IPs are blocked |
| Captive portal | Network has intercepted HTTP (hotel WiFi, airport, corporate MITM) | Fetch canary URL and verify expected response; redirects or unexpected content indicate a captive portal |
| DNS leak (VPN mode) | DNS queries escape the tunnel in full-tunnel VPN mode | Verify queries route through the exit resolver when VPN is active |

### DNS rebinding protection

The service proxy includes a `DNSRebindingGuard` that rejects any request where
a public hostname resolves to a private IP range (RFC 1918, CGNAT, link-local,
loopback). This prevents:

- Browser-based LAN pivoting via WebRTC / fetch requests
- SSRF attacks through Ozma's proxy layer
- Domain name squatting that routes to internal infrastructure

Private-range addresses can be explicitly allow-listed for legitimate local services:

```
POST /api/v1/dns/rebinding/allowlist
{ "entries": ["controller.local", "192.168.1.100"] }
```

### Continuous monitoring

`DNSVerifier` runs a full check suite on controller startup (after a 15-second
delay) and every 5 minutes thereafter. When issues are detected, re-check interval
drops to 60 seconds. Results are surfaced in the dashboard and can be queried via
the API:

```
GET  /api/v1/dns/integrity           — controller's current assessment
GET  /api/v1/dns/integrity/all       — all nodes + controller
POST /api/v1/dns/integrity/run       — trigger immediate check
POST /api/v1/dns/environment         — node/agent submits its own assessment
GET  /api/v1/dns/environment/{id}    — specific node's latest assessment
```

Nodes and agents can run the same checks locally and submit results via
`POST /api/v1/dns/environment`. A node on a network with NXDOMAIN hijacking will
flag this independently of the controller, giving per-node DNS visibility.

---

## Threat Model

| Threat | Mitigation |
|---|---|
| Eavesdropping on HID / audio / video | WireGuard ChaCha20-Poly1305 encryption on all paths |
| Rogue node injecting HID reports | Node must hold private key for an approved WireGuard peer; enrollment requires admin approval |
| Man-in-the-middle on control plane | WireGuard provides mutual auth; control plane only reachable inside the tunnel |
| Unauthorized firmware install | Ed25519 signature required on all images |
| Firmware downgrade attack | Signed payload includes version string; Controller only distributes current or newer versions |
| Stolen node (physical access) | Private key compromise allows that one node until admin revoked; assurance level 3 nodes have non-extractable keys (secure element) — physical theft does not yield the private key |
| Relay server compromise | Relay sees only encrypted WireGuard packets; cannot decrypt or inject traffic |
| Enrollment abuse | Rate-limited; requests require admin approval; mobile enrollment tokens are single-use and 10-minute TTL |
| Token theft (web UI) | JWTs are short-lived (24h, 2–4h for mobile); WireGuard-sourced mesh node requests do not use tokens |
| SSRF via service proxy | Target host validated against blocklist; cloud metadata ranges blocked |
| Open redirect via login | redirect_to validated as relative path only; absolute URLs rejected |
| XSS in login page | All user-controlled values HTML-escaped before rendering |
| Password brute force | Argon2id slows attempts; per-user session caps limit session accumulation |
| Cross-user impersonation | Grantor always set from auth context; body parameters ignored |
| Shared service token leakage | Proxy strips Authorization/Cookie headers before forwarding to backends |
| IdP session hijack | Cookies: httponly + SameSite=lax + secure (HTTPS); sessions expire after 24h |
| Public service exposure | Requires admin scope + explicit confirmation; dashboard warning displayed |
| Lost / stolen phone | WireGuard peer + mTLS cert revoked immediately on DELETE /api/v1/mobile/devices/{id}; hardware-backed keys non-extractable from locked device; TLS session resumption disabled so blocklist is checked on next connection |
| Phone compromised (software exploit) | mTLS private key non-extractable from Keystore/Secure Enclave even with root (TEE/hardware boundary); WireGuard key protected by hardware-backed AES wrap; 30-day cert expiry limits window without active revocation |
| Mobile enrollment QR code theft | Token is single-use and expires in 10 minutes; controller fingerprint in QR binds enrollment response to specific controller; audit log records all attempts including failures |
| Mobile client inheriting mesh node trust | Mobile clients assigned 10.202.0.0/16, excluded from wireguard_bypass_subnets; always require mTLS or JWT |
| Fake Ozma app on attacker device | Android Key Attestation / App Attest proves key generated on genuine hardware by genuine app; Play Integrity confirms device integrity — all checked at enrollment |
| Third-party app access (Jellyfin etc.) without mTLS | Protected by WireGuard tunnel only; no mTLS — security bounded by WireGuard key storage quality (TEE-wrapped on hardware-backed devices) |
| DNS rebinding attack (browser pivot to LAN) | DNSRebindingGuard rejects proxy requests where a public name resolves to a private/RFC-1918 address; allowlist required for any legitimate private-range endpoint |
| Transparent DNS interception (ISP port-53 proxy) | DNSVerifier compares system resolver against DoH reference for stable canary names; mismatch flagged and surfaced in dashboard |
| NXDOMAIN hijacking (ISP search assist) | DNSVerifier queries an IANA-reserved .invalid TLD; any non-NXDOMAIN response is flagged as NXDOMAIN hijacking |
| Captive portal (hotel / airport WiFi) | Captive portal detection run on startup and periodically; detected portals surface as warnings — VPN or mTLS operations will not work until portal is cleared |
| DNSSEC validation bypass | DoH resolver with DNSSEC validation checks known-valid and known-broken signed zones; resolver that doesn't validate is flagged |
| DNS leak in VPN full-tunnel mode | DNS leak check verifies queries route through tunnel resolver in full-tunnel VPN mode |
