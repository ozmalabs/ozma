import type { FetchLike } from './intentCore'

export const RECEIVER_INFO_PATH = '/api/v1/media/receiver'
export const RECEIVER_PLAY_PATH = '/api/v1/media/receiver/play'
export const RECEIVER_CONTROL_PATH = '/api/v1/media/receiver/control'
export const RECEIVER_HEARTBEAT_MS = 20_000

export type KodiReceiverAction =
  | 'pause'
  | 'resume'
  | 'seek'
  | 'observe'
  | 'stop'
  | 'heartbeat'

export const KODI_RECEIVER_ACTIONS: readonly KodiReceiverAction[] = [
  'pause', 'resume', 'seek', 'observe', 'stop', 'heartbeat',
]

const EFFECT_ACTIONS: ReadonlySet<KodiReceiverAction> = new Set([
  'pause', 'resume', 'seek', 'stop',
])

export interface KodiReceiverInfo {
  device_id: string
  target: string
}

export interface KodiReceiverSnapshot {
  session_id: string
  generation: number
  owner_id: string
  device_id: string
  offer_id: string
  encoder_id: string
  destination_id: string
  state: string
  active: boolean
  feedback_available: boolean
  confirmed: boolean
  player_id: number | null
  media_type: string | null
  provider_item_id: string | null
  position_ms: number | null
  speed: number | null
}

export interface KodiReceiverSession {
  sessionId: string
  generation: number
  offerId: string
}

/** Displayable observation derived only from confirmed receiver feedback. */
export interface KodiReceiverObservation {
  state: string
  positionMs: number | null
  speed: number | null
  playerId: number | null
}

export interface KodiReceiverState {
  info: KodiReceiverInfo | null
  infoStatus: 'idle' | 'loading' | 'available' | 'hidden' | 'error'
  infoError: string | null
  snapshot: KodiReceiverSnapshot | null
  observation: KodiReceiverObservation | null
  confirmedStopped: boolean
  bound: KodiReceiverSession | null
  remoteBound: boolean
  busy: boolean
  busyAction: 'play' | KodiReceiverAction | null
  error: string | null
  stale: boolean
  playOutcomeUnknown: boolean
  ambiguousEffect: boolean
  outcomeUnknown: boolean
  heartbeatActive: boolean
  canPlay: boolean
  canEffect: boolean
  canObserve: boolean
}

export interface KodiReceiverTimers {
  setInterval(callback: () => void, ms: number): unknown
  clearInterval(handle: unknown): void
}

const defaultTimers: KodiReceiverTimers = {
  setInterval: (callback, ms) => globalThis.setInterval(callback, ms),
  clearInterval: handle => globalThis.clearInterval(handle as ReturnType<typeof setInterval>),
}

export interface ManagedKodiReceiverOptions {
  fetchImpl: FetchLike
  timers?: KodiReceiverTimers
  heartbeatMs?: number
  onChange?: (state: KodiReceiverState) => void
}

interface ReceiverRequestError {
  status: number
  code: string | null
  message: string
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === 'object' && !Array.isArray(value)
}

function isNonEmptyString(value: unknown): value is string {
  return typeof value === 'string' && value.trim().length > 0 && value.length <= 512
}

function isPositiveInteger(value: unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 1
}

function isNullableString(value: unknown): value is string | null {
  return value === null || typeof value === 'string'
}

export function parseKodiReceiverInfo(value: unknown): KodiReceiverInfo | null {
  if (!isRecord(value)) return null
  if (!isNonEmptyString(value.device_id) || !isNonEmptyString(value.target)) return null
  return { device_id: value.device_id, target: value.target }
}

export function parseKodiReceiverSnapshot(value: unknown): KodiReceiverSnapshot | null {
  if (!isRecord(value)) return null
  if (
    !isNonEmptyString(value.session_id)
    || !isPositiveInteger(value.generation)
    || !isNonEmptyString(value.owner_id)
    || !isNonEmptyString(value.device_id)
    || !isNonEmptyString(value.offer_id)
    || !isNonEmptyString(value.encoder_id)
    || !isNonEmptyString(value.destination_id)
    || !isNonEmptyString(value.state)
    || typeof value.active !== 'boolean'
    || typeof value.feedback_available !== 'boolean'
    || typeof value.confirmed !== 'boolean'
  ) return null
  if (
    !(value.player_id === null || (typeof value.player_id === 'number' && Number.isSafeInteger(value.player_id)))
    || !isNullableString(value.media_type)
    || !isNullableString(value.provider_item_id)
    || !(value.position_ms === null || (
      typeof value.position_ms === 'number'
      && Number.isSafeInteger(value.position_ms)
      && value.position_ms >= 0
    ))
    || !(value.speed === null || (
      typeof value.speed === 'number'
      && Number.isFinite(value.speed)
      && value.speed >= 0
    ))
  ) return null
  return {
    session_id: value.session_id,
    generation: value.generation,
    owner_id: value.owner_id,
    device_id: value.device_id,
    offer_id: value.offer_id,
    encoder_id: value.encoder_id,
    destination_id: value.destination_id,
    state: value.state,
    active: value.active,
    feedback_available: value.feedback_available,
    confirmed: value.confirmed,
    player_id: value.player_id,
    media_type: value.media_type,
    provider_item_id: value.provider_item_id,
    position_ms: value.position_ms,
    speed: value.speed,
  }
}

/**
 * Return receiver observations only when the adapter reported both confirmed
 * playback and available feedback.  Unconfirmed or withdrawn observations are
 * never displayable as receiver state.
 */
export function kodiReceiverObservation(
  snapshot: KodiReceiverSnapshot | null,
): KodiReceiverObservation | null {
  if (!snapshot || !snapshot.confirmed || !snapshot.feedback_available) return null
  return {
    state: snapshot.state,
    positionMs: snapshot.position_ms,
    speed: snapshot.speed,
    playerId: snapshot.player_id,
  }
}

function isConfirmedStopped(snapshot: KodiReceiverSnapshot | null): boolean {
  return Boolean(
    snapshot
    && snapshot.confirmed
    && snapshot.active === false
    && snapshot.state === 'stopped',
  )
}

function handleMatches(snapshot: KodiReceiverSnapshot, session: KodiReceiverSession): boolean {
  return snapshot.session_id === session.sessionId
    && snapshot.generation === session.generation
    && snapshot.offer_id === session.offerId
}

function handleKey(session: KodiReceiverSession): string {
  return JSON.stringify([session.sessionId, session.generation, session.offerId])
}

async function readReceiverError(response: Response): Promise<ReceiverRequestError> {
  let code: string | null = null
  let message = `Receiver request failed (HTTP ${response.status}).`
  try {
    const body: unknown = await response.json()
    if (isRecord(body)) {
      const detail = body.detail
      if (typeof detail === 'string' && detail.trim()) {
        message = detail.trim().slice(0, 500)
      } else if (isRecord(detail)) {
        if (typeof detail.code === 'string' && detail.code.trim()) {
          code = detail.code.trim().slice(0, 128)
        }
        if (typeof detail.message === 'string' && detail.message.trim()) {
          message = detail.message.trim().slice(0, 500)
        }
      }
    }
  } catch {
    // Keep the status-only, secret-free fallback message.
  }
  return { status: response.status, code, message }
}

const STALE_ERROR_CODES: ReadonlySet<string> = new Set([
  'media_receiver_stale_control',
  'media_receiver_session_unavailable',
  'media_receiver_denied',
  'media_receiver_conflict',
])

function isStaleControlError(error: ReceiverRequestError): boolean {
  if (error.code && STALE_ERROR_CODES.has(error.code)) return true
  return error.status === 403 || error.status === 404 || error.status === 409
}

/**
 * Browser adapter for the optional server-managed Kodi receiver.
 *
 * - Only `discover()` issues a GET on mount; effects are sent only from
 *   explicit user calls.
 * - Every accepted effect is sent once.  A 5xx/network/invalid-reply outcome
 *   for an effect is ambiguous: it is never retried automatically.  Effect
 *   controls remain disabled until an explicit confirmed `observe`.
 * - Heartbeats are tied to the exact bound session/generation and stop on
 *   stop/stale/dispose.  Late replies from old sessions or generations are
 *   ignored and stale sessions disable controls.
 */
export class ManagedKodiReceiverClient {
  private readonly fetchImpl: FetchLike
  private readonly timers: KodiReceiverTimers
  private readonly heartbeatMs: number
  private readonly onChange?: (state: KodiReceiverState) => void

  private disposed = false
  private discoverSequence = 0
  private requestSequence = 0
  private sessionEpoch = 0
  private lastAppliedRequestId = 0
  private busyRequestId: number | null = null
  private busyAction: 'play' | KodiReceiverAction | null = null
  private heartbeatTimer: unknown = null
  private heartbeatRequestId: number | null = null

  private info: KodiReceiverInfo | null = null
  private infoStatus: KodiReceiverState['infoStatus'] = 'idle'
  private infoError: string | null = null
  private bound: KodiReceiverSession | null = null
  private snapshot: KodiReceiverSnapshot | null = null
  private error: string | null = null
  private stale = false
  private playOutcomeUnknown = false
  private ambiguousEffect = false
  private state: KodiReceiverState

  constructor(options: ManagedKodiReceiverOptions) {
    this.fetchImpl = options.fetchImpl
    this.timers = options.timers ?? defaultTimers
    this.heartbeatMs = options.heartbeatMs ?? RECEIVER_HEARTBEAT_MS
    this.onChange = options.onChange
    this.state = this.buildState()
  }

  getState(): KodiReceiverState {
    return this.state
  }

  private buildState(): KodiReceiverState {
    const busy = this.busyAction !== null
    const bound = this.bound
    const remoteBound = bound !== null || this.playOutcomeUnknown
    return {
      info: this.info,
      infoStatus: this.infoStatus,
      infoError: this.infoError,
      snapshot: this.snapshot,
      observation: kodiReceiverObservation(this.snapshot),
      confirmedStopped: isConfirmedStopped(this.snapshot),
      bound,
      remoteBound,
      busy,
      busyAction: this.busyAction,
      error: this.error,
      stale: this.stale,
      playOutcomeUnknown: this.playOutcomeUnknown,
      ambiguousEffect: this.ambiguousEffect,
      outcomeUnknown: this.playOutcomeUnknown || this.ambiguousEffect,
      heartbeatActive: this.heartbeatTimer !== null,
      canPlay: !busy && !remoteBound,
      canEffect: bound !== null
        && !this.stale
        && !busy
        && !this.ambiguousEffect
        && !this.playOutcomeUnknown,
      canObserve: bound !== null
        && !this.stale
        && !busy
        && !this.playOutcomeUnknown,
    }
  }

  private emit(): void {
    if (this.disposed) return
    this.state = this.buildState()
    this.onChange?.(this.state)
  }

  async discover(): Promise<KodiReceiverInfo | null> {
    if (this.disposed) return null
    const sequence = ++this.discoverSequence
    this.infoStatus = 'loading'
    this.infoError = null
    this.emit()

    let response: Response
    try {
      response = await this.fetchImpl(RECEIVER_INFO_PATH, { method: 'GET' })
    } catch {
      if (this.disposed || sequence !== this.discoverSequence) return null
      this.info = null
      this.infoStatus = 'error'
      this.infoError = 'Managed Kodi receiver is unavailable.'
      this.emit()
      return null
    }
    if (this.disposed || sequence !== this.discoverSequence) return null

    if (response.status === 404) {
      this.info = null
      this.infoStatus = 'hidden'
      this.infoError = null
      this.emit()
      return null
    }
    if (!response.ok) {
      const requestError = await readReceiverError(response)
      if (this.disposed || sequence !== this.discoverSequence) return null
      this.info = null
      this.infoStatus = 'error'
      this.infoError = requestError.message
      this.emit()
      return null
    }

    const raw: unknown = await response.json().catch(() => null)
    if (this.disposed || sequence !== this.discoverSequence) return null
    const info = parseKodiReceiverInfo(raw)
    if (!info) {
      this.info = null
      this.infoStatus = 'error'
      this.infoError = 'Managed Kodi receiver returned invalid information.'
      this.emit()
      return null
    }
    this.info = info
    this.infoStatus = 'available'
    this.infoError = null
    this.emit()
    return info
  }

  async play(
    offerId: string,
    options: { localActive?: boolean } = {},
  ): Promise<KodiReceiverSnapshot | null> {
    if (this.disposed) return null
    if (!isNonEmptyString(offerId)) {
      this.error = 'An offer is required to play on the receiver.'
      this.emit()
      return null
    }
    if (options.localActive === true) {
      this.error = 'Local playback is active; stop it before playing on the receiver.'
      this.emit()
      return null
    }
    if (this.busyAction !== null) return null
    if (this.bound !== null) {
      this.error = 'The receiver already has an active playback session.'
      this.emit()
      return null
    }
    if (this.playOutcomeUnknown) {
      this.error = 'The previous receiver play outcome is unknown; do not retry automatically. Check the receiver before trying again.'
      this.emit()
      return null
    }

    const requestId = ++this.requestSequence
    const epochAtStart = this.sessionEpoch
    this.busyRequestId = requestId
    this.busyAction = 'play'
    this.error = null
    this.stale = false
    this.ambiguousEffect = false
    this.emit()

    try {
      let response: Response
      try {
        response = await this.fetchImpl(RECEIVER_PLAY_PATH, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ offer_id: offerId }),
        })
      } catch {
        if (this.disposed || epochAtStart !== this.sessionEpoch || this.busyRequestId !== requestId) {
          return null
        }
        this.playOutcomeUnknown = true
        this.error = 'Receiver play outcome is unknown; check the receiver before trying again.'
        this.emit()
        return null
      }
      if (this.disposed || epochAtStart !== this.sessionEpoch || this.busyRequestId !== requestId) {
        return null
      }

      if (!response.ok) {
        const requestError = await readReceiverError(response)
        if (this.disposed || epochAtStart !== this.sessionEpoch || this.busyRequestId !== requestId) {
          return null
        }
        if (response.status >= 500) {
          this.playOutcomeUnknown = true
          this.error = `${requestError.message} Do not retry automatically; check the receiver.`
        } else {
          this.error = requestError.message
        }
        this.emit()
        return null
      }

      const raw: unknown = await response.json().catch(() => null)
      if (this.disposed || epochAtStart !== this.sessionEpoch || this.busyRequestId !== requestId) {
        return null
      }
      const snapshot = parseKodiReceiverSnapshot(raw)
      if (
        !snapshot
        || snapshot.offer_id !== offerId
        || (this.info && snapshot.device_id !== this.info.device_id)
      ) {
        // The POST is an effect; an untrustworthy reply is ambiguous and
        // must not cause an automatic replay.
        this.playOutcomeUnknown = true
        this.error = 'Receiver play response was invalid; outcome is unknown, so do not retry automatically.'
        this.emit()
        return null
      }

      this.sessionEpoch += 1
      this.snapshot = snapshot
      this.bound = {
        sessionId: snapshot.session_id,
        generation: snapshot.generation,
        offerId: snapshot.offer_id,
      }
      this.lastAppliedRequestId = requestId
      this.stale = false
      this.playOutcomeUnknown = false
      this.ambiguousEffect = false
      this.error = null
      if (snapshot.active) {
        this.startHeartbeat(this.bound)
      } else {
        this.stopHeartbeat()
        this.bound = null
        this.stale = !snapshot.confirmed
      }
      this.emit()
      return snapshot
    } finally {
      if (this.busyRequestId === requestId) {
        this.busyRequestId = null
        this.busyAction = null
        this.emit()
      }
    }
  }

  async control(
    action: KodiReceiverAction,
    options: { positionSeconds?: number } = {},
  ): Promise<KodiReceiverSnapshot | null> {
    if (this.disposed) return null
    if (!KODI_RECEIVER_ACTIONS.includes(action)) {
      this.error = 'Receiver control action is unsupported.'
      this.emit()
      return null
    }
    if (action === 'seek') {
      const position = options.positionSeconds
      if (
        typeof position !== 'number'
        || !Number.isSafeInteger(position)
        || position < 0
      ) {
        this.error = 'Receiver seek requires a non-negative whole number of seconds.'
        this.emit()
        return null
      }
    } else if (options.positionSeconds !== undefined) {
      this.error = 'Receiver position_seconds is only valid for seek.'
      this.emit()
      return null
    }

    const bound = this.bound
    if (!bound || this.stale || this.playOutcomeUnknown) {
      this.error = 'No active receiver session is available.'
      this.emit()
      return null
    }
    if (this.busyAction !== null) return null
    const isEffect = EFFECT_ACTIONS.has(action)
    if (action === 'heartbeat') {
      return await this.sendHeartbeat(this.sessionEpoch, { ...bound })
    }
    if (isEffect && this.ambiguousEffect) {
      this.error = 'A previous receiver control outcome is unknown; observe the receiver before sending another control.'
      this.emit()
      return null
    }

    const handle = { ...bound }
    const requestId = ++this.requestSequence
    const epochAtStart = this.sessionEpoch
    this.busyRequestId = requestId
    this.busyAction = action
    this.error = null
    this.emit()

    const body: Record<string, unknown> = {
      session_id: handle.sessionId,
      generation: handle.generation,
      action,
    }
    if (action === 'seek') body.position_seconds = options.positionSeconds

    try {
      let response: Response
      try {
        response = await this.fetchImpl(RECEIVER_CONTROL_PATH, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(body),
        })
      } catch {
        if (this.disposed || epochAtStart !== this.sessionEpoch || this.busyRequestId !== requestId) {
          return null
        }
        if (isEffect) {
          this.ambiguousEffect = true
          this.error = `Receiver ${action} outcome is unknown; observe the receiver before sending another command.`
        } else {
          this.error = `Receiver ${action} request failed.`
        }
        this.emit()
        return null
      }
      if (this.disposed || epochAtStart !== this.sessionEpoch || this.busyRequestId !== requestId) {
        return null
      }

      if (!response.ok) {
        const requestError = await readReceiverError(response)
        if (this.disposed || epochAtStart !== this.sessionEpoch || this.busyRequestId !== requestId) {
          return null
        }
        this.handleControlError(requestError, isEffect)
        return null
      }

      const raw: unknown = await response.json().catch(() => null)
      if (this.disposed || epochAtStart !== this.sessionEpoch || this.busyRequestId !== requestId) {
        return null
      }
      const snapshot = parseKodiReceiverSnapshot(raw)
      if (!snapshot) {
        if (isEffect) {
          this.ambiguousEffect = true
          this.error = `Receiver ${action} response was invalid; observe the receiver before sending another command.`
        } else {
          this.error = `Receiver ${action} response was invalid.`
        }
        this.emit()
        return null
      }
      if (!handleMatches(snapshot, handle)) {
        this.markStale('Receiver returned stale playback feedback.')
        return null
      }
      if (requestId < this.lastAppliedRequestId) return null
      this.applySnapshot(snapshot, requestId, action)
      this.emit()
      return snapshot
    } finally {
      if (this.busyRequestId === requestId) {
        this.busyRequestId = null
        this.busyAction = null
        this.emit()
      }
    }
  }

  private async sendHeartbeat(
    epoch: number,
    handle: KodiReceiverSession,
  ): Promise<KodiReceiverSnapshot | null> {
    if (
      this.disposed
      || epoch !== this.sessionEpoch
      || this.busyAction !== null
      || this.heartbeatRequestId !== null
    ) return null
    if (!this.bound || handleKey(this.bound) !== handleKey(handle)) return null

    const requestId = ++this.requestSequence
    this.heartbeatRequestId = requestId
    try {
      let response: Response
      try {
        response = await this.fetchImpl(RECEIVER_CONTROL_PATH, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            session_id: handle.sessionId,
            generation: handle.generation,
            action: 'heartbeat',
          }),
        })
      } catch {
        if (this.heartbeatRequestId === requestId) this.heartbeatRequestId = null
        if (
          !this.disposed
          && epoch === this.sessionEpoch
          && this.bound
          && handleKey(this.bound) === handleKey(handle)
        ) {
          this.error = this.error ?? 'Receiver heartbeat is unavailable.'
          this.emit()
        }
        return null
      }
      if (
        this.disposed
        || epoch !== this.sessionEpoch
        || !this.bound
        || handleKey(this.bound) !== handleKey(handle)
      ) {
        if (this.heartbeatRequestId === requestId) this.heartbeatRequestId = null
        return null
      }

      if (!response.ok) {
        const requestError = await readReceiverError(response)
        if (this.heartbeatRequestId === requestId) this.heartbeatRequestId = null
        if (
          this.disposed
          || epoch !== this.sessionEpoch
          || !this.bound
          || handleKey(this.bound) !== handleKey(handle)
        ) return null
        this.handleControlError(requestError, false)
        return null
      }

      const raw: unknown = await response.json().catch(() => null)
      if (
        this.disposed
        || epoch !== this.sessionEpoch
        || !this.bound
        || handleKey(this.bound) !== handleKey(handle)
      ) {
        if (this.heartbeatRequestId === requestId) this.heartbeatRequestId = null
        return null
      }
      this.heartbeatRequestId = null
      const snapshot = parseKodiReceiverSnapshot(raw)
      if (!snapshot) {
        this.error = 'Receiver heartbeat response was invalid.'
        this.emit()
        return null
      }
      if (!handleMatches(snapshot, handle)) {
        this.markStale('Receiver returned stale playback feedback.')
        return null
      }
      if (requestId < this.lastAppliedRequestId) return null
      this.applySnapshot(snapshot, requestId, 'heartbeat')
      this.emit()
      return snapshot
    } finally {
      if (this.heartbeatRequestId === requestId) this.heartbeatRequestId = null
    }
  }

  private applySnapshot(
    snapshot: KodiReceiverSnapshot,
    requestId: number,
    action: KodiReceiverAction,
  ): void {
    this.lastAppliedRequestId = requestId
    this.snapshot = snapshot
    this.error = null
    if (!snapshot.active) {
      this.stopHeartbeat()
      this.bound = null
      this.ambiguousEffect = false
      this.stale = !snapshot.confirmed
      this.sessionEpoch += 1
      if (!snapshot.confirmed) {
        this.error = 'Receiver playback session is no longer active.'
      }
      return
    }
    if (action === 'observe' && snapshot.confirmed && snapshot.feedback_available) {
      // Explicit confirmed observation reconciles a prior ambiguous effect.
      this.ambiguousEffect = false
    }
  }

  private handleControlError(error: ReceiverRequestError, isEffect: boolean): void {
    if (isStaleControlError(error)) {
      this.markStale(error.message)
      return
    }
    if (isEffect && (error.status >= 500 || error.code === 'media_receiver_outcome_unknown')) {
      this.ambiguousEffect = true
      this.error = `${error.message} Observe the receiver before sending another command.`
      this.emit()
      return
    }
    this.error = error.message
    this.emit()
  }

  private markStale(message: string): void {
    this.stopHeartbeat()
    this.bound = null
    this.snapshot = null
    this.stale = true
    this.ambiguousEffect = false
    this.error = message
    this.lastAppliedRequestId = 0
    this.sessionEpoch += 1
    this.emit()
  }

  private startHeartbeat(session: KodiReceiverSession): void {
    this.stopHeartbeat()
    const epoch = this.sessionEpoch
    const key = handleKey(session)
    this.heartbeatTimer = this.timers.setInterval(() => {
      if (this.disposed || epoch !== this.sessionEpoch) return
      if (!this.bound || handleKey(this.bound) !== key) return
      if (this.busyAction !== null || this.heartbeatRequestId !== null) return
      void this.sendHeartbeat(epoch, session)
    }, this.heartbeatMs)
  }

  private stopHeartbeat(): void {
    if (this.heartbeatTimer !== null) {
      this.timers.clearInterval(this.heartbeatTimer)
      this.heartbeatTimer = null
    }
    this.heartbeatRequestId = null
  }

  dispose(): void {
    if (this.disposed) return
    this.disposed = true
    this.discoverSequence += 1
    this.sessionEpoch += 1
    this.stopHeartbeat()
    this.bound = null
  }
}
