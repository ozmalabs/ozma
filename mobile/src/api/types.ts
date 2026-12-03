/**
 * TypeScript types for the Ozma controller API.
 * All types map directly to JSON responses from the controller's FastAPI endpoints.
 *
 * `generated.ts` holds the controller's OpenAPI projection (`npm run gen:api`).
 * Endpoints with a Pydantic response model are aliased to their generated
 * component; the remaining hand-written DTOs cover routes that are still
 * untyped `dict` endpoints. See README.md for coverage and the migration gate.
 */

import type {components} from './generated';

type Schemas = components['schemas'];

// ── Auth ─────────────────────────────────────────────────────────────────────

/**
 * Shape of the OIDC token endpoint (`/auth/token`), which delegates to the
 * configured identity provider and is not part of the controller's static
 * OpenAPI schema. `POST /api/v1/auth/token` uses `ControllerTokenResponse`.
 */
export interface AuthTokenResponse {
  access_token: string;
  token_type: string;
  expires_in: number;
  scope: string;
}

export interface OIDCTokens {
  access_token: string;
  refresh_token: string | null;
  id_token: string | null;
  expires_at: number; // Unix timestamp in seconds
  scopes: string[];
}

// ── Cameras ──────────────────────────────────────────────────────────────────

export type PrivacyLevel = Schemas['CameraPrivacyResponse']['level'];

export type PrivacyZone = Schemas['PrivacyZoneResponse'];

/**
 * `GET /api/v1/cameras` / `GET /api/v1/cameras/{id}`.
 *
 * The generated model includes every field the controller returns (`path`,
 * privacy details) plus the optional camera-node/Frigate fields the mobile UI
 * reads when a producer supplies them.
 */
export type Camera = Schemas['CameraResponse'];

export type CameraListResponse = Schemas['CameraListResponse'];

export interface CameraAccessLogEntry {
  camera_id: string;
  client: string;
  accessed_at: string;
  action: string;
}

// ── Machines / Nodes ─────────────────────────────────────────────────────────

export type MachineClass = 'workstation' | 'server' | 'kiosk' | 'camera';

export interface NodeInfo {
  id: string;
  name: string;
  host: string;
  port: number;
  machine_class: MachineClass;
  /** ISO 8601 timestamp of last heartbeat */
  last_seen: string | null;
  online: boolean;
  mac_address: string | null;
  camera_streams: CameraStream[];
  frigate_host: string | null;
  frigate_port: number | null;
  direct_registered: boolean;
  agent_connected: boolean;
  ip_address: string | null;
  platform: string | null;
  os_version: string | null;
}

export interface CameraStream {
  url: string;
  name: string;
  type: 'hls' | 'mjpeg' | 'rtsp';
}

export interface NodeListResponse {
  nodes: NodeInfo[];
  active_node_id: string | null;
}

export interface WoLResponse {
  ok: boolean;
  message: string;
  mac: string | null;
}

// ── Notifications ─────────────────────────────────────────────────────────────

export type NotificationPlatform = Schemas['PushRegistration']['platform'];

/** Request body for `POST /api/v1/push/register` (still a plain `dict` route). */
export interface PushRegisterRequest {
  device_token: string;
  platform: NotificationPlatform;
  /** Optional label shown in device list */
  device_name?: string;
}

export type PushRegistration = Schemas['PushRegistration'];

export type PushRegisterResponse = Schemas['PushRegisterResponse'];

export type NotificationRecord = Schemas['NotificationRecord'];

/** The `?format=mobile` branch of `GET /api/v1/notifications`. */
export type NotificationListResponse =
  Schemas['NotificationMobileListResponse'];

// ── Guest invites ─────────────────────────────────────────────────────────────

export type GuestInvite = Schemas['GuestInvite'];

/** Request body for `POST /api/v1/guests/invite` (still a plain `dict` route). */
export interface GuestInviteRequest {
  label?: string;
  camera_ids?: string[];
  /** Duration in seconds. Defaults to 7 days. */
  ttl?: number;
}

export type GuestInviteResponse = Schemas['GuestInviteResponse'];

export type GuestListResponse = Schemas['GuestListResponse'];

// ── Controller info ───────────────────────────────────────────────────────────

export interface ControllerInfo {
  name: string;
  version: string;
  edition: string;
  node_count: number;
  active_node_id: string | null;
}

// ── API error ─────────────────────────────────────────────────────────────────

export interface ApiError {
  detail: string;
  status: number;
}

export class OzmaApiError extends Error {
  constructor(
    public readonly status: number,
    public readonly detail: string,
  ) {
    super(`API error ${status}: ${detail}`);
    this.name = 'OzmaApiError';
  }
}

// ── Room correction ───────────────────────────────────────────────────────────

export interface EQBand {
  type: 'peak' | 'low_shelf' | 'high_shelf';
  freq: number;
  gain: number;
  q: number;
}

export interface CorrectionProfile {
  id: string;
  name: string;
  created_at: number;
  bands: EQBand[];
  mic_type: string;
  phone_model: string;
  target_curve: string;
  room_name: string;
  node_id: string;
  active: boolean;
  band_count: number;
}

export interface RoomCorrectionStatus {
  available: boolean;
  phone_models: string[];
  target_curves: string[];
  active_profile_id?: string;
}

export interface AudioSink {
  name: string;
  description: string;
}

// ── Mobile camera / WHIP ──────────────────────────────────────────────────────

/**
 * A WHIP ingest session on the controller.
 * `MobileSession.to_dict()` only emits `connecting` or `active`; ended
 * sessions are removed from the controller's session table.
 */
export type MobileSession = Schemas['MobileSessionResponse'];

/**
 * A saved stream destination on the mobile client.
 * Matches the StreamTarget interface in mobile/src/webcam/StreamTargets.ts.
 */
export interface StreamTarget {
  id: string;
  name: string;
  type: 'ozma' | 'whip_external' | 'rtmp_relay';
  url: string;
  relayWhipEndpoint?: string;
}
