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

| Metric | Count |
|---|---:|
| Paths / operations | 909 / 1096 |
| Operations with a typed 2xx JSON response | 3 (0.27%) |
| — named component (`$ref` or union) | 2 |
| — typed inline map | 1 |
| Operations with placeholder `additionalProperties: true` or bare `title` | 1091 |
| Operations with no JSON 2xx schema | 2 |
| Component schemas | 131 |
| Operations with a `$ref` request body | 119 (112 distinct models) |
| Mobile hand-written exports replaced by generated types | 0 of 30 |

No names were migrated or re-exported from `types.ts`: no mobile-facing route
has a schema that matches a hand-written DTO. The three typed responses are
`/health` (string map),
`PUT /api/v1/apps/{app_id}/remote-display-ir/bindings`
(`PresentationBinding-Output`), and `POST /api/v1/remote-control` (a union of
the `RemoteControl*Response` models). Everything the mobile app calls is a
legacy `dict` route: FastAPI emits `additionalProperties: true` for those, which
is not a usable typed contract.

## Hand-written types: status and reason

| Types | Status | Reason |
|---|---|---|
| `AuthTokenResponse`, `OIDCTokens` | manual | `/api/v1/auth/token` takes a `dict` body and has no response model/schema. OIDC tokens are client-side state. |
| `Camera`, `CameraListResponse`, `CameraAccessLogEntry`, `PrivacyLevel`, `PrivacyZone` | manual | Camera routes accept `body: dict = {}` and return dicts; response schemas are `additionalProperties: true`. |
| `NodeInfo`, `CameraStream`, `NodeListResponse`, `WoLResponse`, `MachineClass` | manual | Node/status routes return dicts; no node component schema exists. |
| `PushRegisterRequest`, `PushRegistration`, `PushRegisterResponse`, `NotificationPlatform` | manual | Push routes use `body: dict = {}`; registration records are plain dicts. |
| `NotificationRecord`, `NotificationListResponse` | manual | Notification list/read routes return dicts. |
| `GuestInvite`, `GuestInviteRequest`, `GuestInviteResponse`, `GuestListResponse` | manual | Guest invite routes use `body: dict = {}`; invite records are plain dicts. |
| `ControllerInfo` | manual | `/api/v1/status` returns a dict. |
| `EQBand`, `CorrectionProfile`, `RoomCorrectionStatus`, `AudioSink` | manual | Room-correction routes return dicts. |
| `MobileSession` | manual | Mirrors `MobileSession.to_dict()` in `controller/mobile_camera.py`; not a Pydantic model in the schema. |
| `StreamTarget` | manual | Client-local persisted model, not a controller wire type. |
| `ApiError`, `OzmaApiError` | manual | Error envelope/class, not a controller schema. |

The generated request models (for scenarios, mesh CA, remote control, vault,
jobs, and similar routes) do not correspond to any mobile DTO. Migrating them
would require a mobile feature that uses those endpoints.

## Remaining blocker

Add Pydantic request/response models to the mobile-facing controller routes
(cameras, nodes/status, notifications, push, guests, room correction, WHIP) and
reference them from the route decorators. Regenerate this schema first; only
then can the hand-written DTOs be replaced and deleted without inventing
guesses from docstrings or runtime dicts.
