# Controller integration for Ozma Mesh Vault

The [standalone controller policy workspace](../mesh-vault-policy/README.md)
now exercises V5/V7 metadata decisions with two synthetic nodes. It has no
production routes. See the [companion implementation and phase gates](https://github.com/ozmalabs/ozmaos/tree/research/ozma-mesh-vault-v1/mesh-vault).

Proposed companion to the [shared implementation design](https://github.com/ozmalabs/ozmaos/tree/research/ozma-mesh-vault-v1/docs/mesh-vault).
The controller can host an explicitly provisioned native vault authority and
distribute policy. It must not gain ambient access to personal credentials.

## Component boundaries

* Keep [controller keystore](../ozma-controller-keystore/src/lib.rs) keys,
  leases, recovery and existing `secrets.*` wire behavior unchanged. Evaluate
  reusable wrapping, scoped handle and crash-safe rewrap code in a shared
  library. Give every new vault separate key custody and persistence.
* Keep [identity services](../ozma-identity-services/src/vault.rs) responsible
  for the existing Vaultwarden lifecycle. A future item adapter needs its own
  supported user authorization and capability declarations. Administrative
  configuration and SSO enrollment do not authorize item access.
* Introduce an independently deployable Rust service and a provider-neutral
  client library. Clients include OzmaOS, other desktop hosts, CLI tools,
  browser, managed workloads and authorized automation. The first local slice
  must work with the controller disconnected and no external password manager:
  the local authority must be present and unlocked, with current local policy.
  A remote authority cannot be replaced by a disconnected cache.

## Controller responsibilities

1. Register an opaque vault ID, tenant, authority node, custody class, supported
   operations, evidence version and policy epoch. Publish only explicitly
   discoverable metadata. Keep adapter endpoints in trusted policy.
2. Distribute authenticated policy changes and device revocation. Require the
   serving authority to validate user or workload delegation in addition to
   mesh membership. Expired policy, missing authority or unsupported constraints
   suspend use. Do not proxy plaintext through the controller API or event bus.
3. Expose health, policy revision and audit references to authorized operators.
   Access to observability must not allow inspection of item values, origin
   names, usernames, active handles or recovery material.
4. Admit a service-specific vault only after explicit enrollment. Keep device
   bootstrap, account verification, controller signing and personal recovery
   outside general-purpose item operations.

## Incremental migration

Start with a synthetic personal item and a service-only operation in separate
vaults. Introduce a second provider through metadata adoption; no export or
bulk copy. For each existing consumer inventory required rights, assign a new
grant, compare decisions without duplicating material, then explicitly switch
one consumer. Preserve original records until rollback and upstream credential
rotation are tested. Never dual-write secret values or silently select a
different backend. Keep all new operations disabled in installed profiles
until the corresponding delivery gates pass.
