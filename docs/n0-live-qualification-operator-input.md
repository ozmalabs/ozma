# N0 live qualification — operator input

This is a **preflight input template**, not authorization, a test procedure, or evidence that qualification occurred. Complete it with the system owner before any live work. Keep secrets out of this document; provide credentials only through the separately approved secure channel. Blank, uncertain, or unapproved items mean **no live action**.

## Target systems and scope

- Linux target owner / approver (name, role, contact):
- Linux target identity (asset/host label; do not include secrets):
- Distro, release, architecture:
- Kernel release/build and relevant modules:
- Interface(s) in scope (name, MAC/management identity, purpose):
- Interface ownership and current manager (NetworkManager, systemd-networkd, other):
- RouterOS owner / approver (name, role, contact):
- RouterOS device identity and location:
- Exact model, hardware revision, RouterBOARD identifier:
- RouterOS version/build and architecture:
- API type/version and enabled endpoint/service (REST/API/API-SSL):
- Explicitly authorized resources (interfaces, bridges, VLANs, addresses, routes, rules, or other named objects):
- Explicitly excluded resources / prohibited changes:

## Access and operational control

- Read-only credential delivery channel and responsible issuer (reference only; **never paste credentials, tokens, keys, or password-bearing URLs here**):
- Credential scope, expiry, and confirmed read-only permissions:
- Privileged account/service identity, exact privilege required, and approving owner:
- Service/process ownership on Linux and RouterOS (who may stop/restart/change it; dependencies):
- Out-of-band recovery method, verified availability, operator, and recovery steps/reference:
- Maintenance window (date, timezone, start/end) and change/ticket reference:
- Stop conditions and escalation contact:

## Authorized test boundary

- Exact authorized source and destination endpoints (addresses/ports; identify which party owns each):
- Named test flows/protocols and direction:
- Permitted operations and expected observable outcome:
- Rate, duration, and traffic/data limits:
- Explicitly prohibited flows, endpoints, scans, writes, or production-impacting actions:
- Confirmation that all endpoint owners approved these exact flows:

## Evidence handling

- Evidence custodian and approved storage location (reference/URI only; no credentials):
- Evidence to retain (timestamps/timezone, versions, sanitized command/API output, logs, change record, results):
- Redaction rules and secret-handling method:
- Retention period, access controls, and deletion/expiry date:
- Operator and approver sign-off, with date:

## Release gate

Before any live qualification, the operator and system owner must resolve every applicable field, verify the read credential is read-only, confirm the named resource and flow boundary, and prove the recovery path is available. This checklist does not grant permission: authorization must come from the responsible owners through the applicable change-control process. Preserve the completed operator evidence separately; this template is not a replacement for it.
