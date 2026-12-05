# Mobile REST types and controller OpenAPI

The controller's HTTP surface is large but only lightly typed. `types.ts` is
still the source of truth for the mobile REST DTOs; `generated.ts` is the
OpenAPI projection of the same controller and is committed so imports do not
need Python or `openapi-typescript` at build time.

## Regenerating

```bash
# From the repository root. Uses fake state; no hardware or blake3 needed.
python3 scripts/gen-controller-openapi.py

cd mobile
npm install
npm run gen:api          # ../docs/openapi-controller.json -> src/api/generated.ts
```

`scripts/requirements-openapi.txt` pins FastAPI/Pydantic because they determine
the resolved schema shape. CI (`controller-openapi.yml`) regenerates the JSON
and fails on drift.

## Coverage (generated 2026-12-03)

| Metric | Before | After |
|---|---:|---:|
| Paths / operations | 909 / 1096 | 909 / 1096 |
| Operations with a typed 2xx JSON response | 3 (0.27%) | 18 (1.64%) |
| — named component (`$ref` or union) | 2 | 17 |
| — typed inline map | 1 | 1 |
| Operations with placeholder `additionalProperties: true` or bare `title` | 1091 | 1076 |
| Operations with no JSON 2xx schema | 2 | 2 |
| Component schemas | 131 | 154 |
| Mobile hand-written exports replaced by generated types | 0 of 31 | 13 of 31 |

The fifteen newly typed operations are:

| Method / path | Response model |
|---|---|
| `POST /api/v1/auth/token` | `ControllerTokenResponse` (`user` omitted for password-only login) |
| `GET /api/v1/nodes` | `NodeListResponse` → `NodeResponse` |
| `GET /api/v1/nodes/{node_id}` | `NodeResponse` |
| `GET /api/v1/scenarios` | `ScenarioListResponse` → `ScenarioResponse` |
| `GET /api/v1/scenarios/{scenario_id}` | `ScenarioResponse` |
| `GET /api/v1/cameras` | `CameraListResponse` → `CameraResponse` |
| `GET /api/v1/cameras/{camera_id}` | `CameraResponse` \| `WhipSessionListResponse` (the legacy `whip` alias) |
| `GET /api/v1/notifications` | `NotificationMobileListResponse` \| `NotificationChannelListResponse` |
| `GET /api/v1/guests` | `GuestListResponse` |
| `POST /api/v1/guests/invite` | `GuestInviteResponse` |
| `GET /api/v1/guests/invite/{invite_id}` | `GuestInvite` |
| `POST /api/v1/push/register` | `PushRegisterResponse` |
| `GET /api/v1/push/registrations` | `PushRegistrationListResponse` |
| `GET /api/v1/cameras/whip` | `WhipSessionListResponse` |
| `GET /api/v1/cameras/whip/{session_id}` | `MobileSessionResponse` |

Models live in `controller/api_models.py` and are attached to routes in
`controller/api.py`. Routes that conditionally omit keys use
`response_model_exclude_unset=True`, so the modelled responses are byte-for-byte
the same as the previous dictionaries.

## Migrated types

`types.ts` now aliases these exports directly to `generated.ts` components:

| Type | Generated component |
|---|---|
| `PrivacyLevel` | `CameraPrivacyResponse["level"]` |
| `PrivacyZone` | `PrivacyZoneResponse` |
| `Camera` | `CameraResponse` |
| `CameraListResponse` | `CameraListResponse` |
| `NotificationPlatform` | `PushRegistration["platform"]` |
| `PushRegistration` | `PushRegistration` |
| `PushRegisterResponse` | `PushRegisterResponse` |
| `NotificationRecord` | `NotificationRecord` |
| `NotificationListResponse` | `NotificationMobileListResponse` |
| `GuestInvite` | `GuestInvite` |
| `GuestInviteResponse` | `GuestInviteResponse` |
| `GuestListResponse` | `GuestListResponse` |
| `MobileSession` | `MobileSessionResponse` |

## Hand-written types: status and reason

| Types | Status | Reason |
|---|---|---|
| `AuthTokenResponse`, `OIDCTokens` | manual | These describe the IdP-backed OIDC `/auth/token` response and client-side token state. `POST /api/v1/auth/token` now has `ControllerTokenResponse`, whose `token`/`scopes` shape is intentionally not the OIDC shape. |
| `NodeInfo`, `CameraStream`, `NodeListResponse` | manual | `NodeResponse` is typed, but its wire shape (`host`, `role`, `hw`, `proto_*`, monotonic `last_seen`) does not match this DTO (`name`, `online`, `mac_address`, ISO `last_seen`). Reconciling the machine-list UI and controller payload is separate work. |
| `WoLResponse` | manual | Controller returns `{ok, mac}`; the DTO also declares `message`, which the controller does not send. |
| `ControllerInfo` | manual | The app calls `/api/v1/info`, which is not a controller route; the real snapshot is `/api/v1/status` and is still a `dict`. |
| `CameraAccessLogEntry` | manual | `GET /api/v1/cameras/access-log` is still an untyped `dict` route. |
| `PushRegisterRequest`, `GuestInviteRequest` | manual | Request bodies are still `body: dict`; only responses are modelled. |
| `EQBand`, `CorrectionProfile`, `RoomCorrectionStatus`, `AudioSink` | manual | Room-correction routes return dicts. |
| `StreamTarget` | manual | Client-local persisted model, not a controller wire type. |
| `ApiError`, `OzmaApiError` | manual | Error envelope/class, not a controller schema. |

## Remaining blocker

The remaining mobile-facing routes still return untyped dictionaries:
notifications mark-read/test, camera access log, room correction, the status
snapshot, and the request bodies for push/guest/notification actions. Typing
`NodeInfo` requires aligning the machine list with the controller's actual node
payload (or extending that payload) before the DTO can be replaced.
