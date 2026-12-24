import {
  INTENT_OP,
  INTENT_OUTCOME,
  INTENT_STATE,
  PlaybackIntentBridge,
  type FetchLike,
  type IntentObservationOp,
  type IntentOp,
  type IntentOutcome,
  type IntentState,
  type MediaIntentCore,
} from './intentCore'
import {
  admitPlaybackEffect,
  playbackAdmissionState,
  type PlaybackAdmissionOperation,
  type PlaybackAdmissionPayload,
  type PlaybackAdmissionResult,
} from './playbackAdmission'

export const PLAYBACK_OWNER_ID_KEY = 'ozma.playback.owner_id'
export const PLAYBACK_HEARTBEAT_MS = 20_000
export const PLAYBACK_LEASE_TTL_MS = 60_000

export type ServicePlaybackEvent =
  | 'playing'
  | 'paused'
  | 'seeked'
  | 'ended'
  | 'failed'
  | 'heartbeat'
  | 'closed'
  | 'lost'

const TERMINAL_SERVICE_EVENTS: ReadonlySet<ServicePlaybackEvent> = new Set([
  'ended', 'failed', 'closed', 'lost',
])

export interface PlaybackBindingSnapshot {
  offerId: string
  encoderId: string
  destinationId: string
  generation: number
  sessionId: string
  ownerId: string
}

export interface PlaybackOwnerSnapshot {
  state: IntentState
  binding: PlaybackBindingSnapshot | null
  pending: IntentOp | null
  coreSource: 'wasm' | 'mock'
  leaseActive: boolean
  leaseExpiresAt: number | null
  serviceState: string | null
}

export interface OpenPlaybackLeaseRequest {
  offerId: string
  encoderId: string
  destinationId: string
}

export interface PlaybackControlResult {
  accepted: boolean
  result: IntentOutcome
  sequence: number
  reason?: string
  error?: string
}

export interface PlaybackOwnerTimers {
  setInterval(callback: () => void, ms: number): unknown
  clearInterval(handle: unknown): void
  setTimeout(callback: () => void, ms: number): unknown
  clearTimeout(handle: unknown): void
  now(): number
}

const defaultTimers: PlaybackOwnerTimers = {
  setInterval: (callback, ms) => globalThis.setInterval(callback, ms),
  clearInterval: handle => globalThis.clearInterval(handle as ReturnType<typeof setInterval>),
  setTimeout: (callback, ms) => globalThis.setTimeout(callback, ms),
  clearTimeout: handle => globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>),
  now: () => Date.now(),
}

export interface PlaybackOwnerOptions {
  core: MediaIntentCore
  coreSource?: 'wasm' | 'mock'
  ownerId: string
  fetchImpl?: FetchLike
  heartbeatMs?: number
  ttlMs?: number
  timers?: PlaybackOwnerTimers
  onStateChange?: (snapshot: PlaybackOwnerSnapshot) => void
  onLeaseLost?: (reason: string) => void
  onMediaError?: (message: string) => void
  /**
   * True only while an accessible playback-status surface is present,
   * connected and able to report beside the attached media output.  Absence
   * or staleness fails closed; this is UI evidence, not physical output proof.
   */
  statusAvailable?: () => boolean
  /**
   * True only while a real mounted, visible, enabled Stop control can stop
   * this active playback output (including while the UI is busy).  Pending
   * open/render races fail closed until Stop is operable.
   */
  stopReachable?: () => boolean
}

interface PlaybackEventResponse {
  state?: unknown
  generation?: unknown
  sequence?: unknown
}

interface FeedbackItem {
  event: ServicePlaybackEvent
  sequence: number
  positionMs: number
}

interface ActiveLease {
  sessionId: string
  // Controller generation used on the wire (may reset after controller restart).
  generation: number
  // Independent strictly increasing generation bound to the local WASM core.
  localGeneration: number
  // Memory-only: never persisted, logged or exposed in snapshots.
  leaseToken: string
  offerId: string
  encoderId: string
  destinationId: string
  sequence: number
  // Last accepted local observation sequence; initial Ready from open is 0.
  confirmedSequence: number
  expiresAt: number
  lastPositionMs: number
  closing: boolean
  closingPromise: Promise<void> | null
  keepalive: boolean
  invalidated: boolean
  released: boolean
  terminalConfirmed: boolean
  terminalEvent: 'ended' | 'failed' | null
  terminalPromise: Promise<unknown> | null
  heartbeatTimer: unknown
  expiryTimer: unknown
  serviceState: string | null
}

export class PlaybackLeaseError extends Error {
  readonly status: number

  constructor(message: string, status: number) {
    super(message)
    this.name = 'PlaybackLeaseError'
    this.status = status
  }
}

function createRandomOwnerId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return `browser-${crypto.randomUUID()}`
  }
  return `browser-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 12)}`
}

function safeLocalStorage(): Storage | null {
  try {
    return typeof localStorage !== 'undefined' ? localStorage : null
  } catch {
    return null
  }
}

let ephemeralOwnerId: string | null = null

/** Stable random installation identity for this browser player. */
export function getStablePlaybackOwnerId(storage: Storage | null = safeLocalStorage()): string {
  if (storage) {
    try {
      const existing = storage.getItem(PLAYBACK_OWNER_ID_KEY)
      if (existing && existing.trim().length > 0 && existing.length <= 256) return existing
      const created = createRandomOwnerId()
      storage.setItem(PLAYBACK_OWNER_ID_KEY, created)
      return created
    } catch {
      // Fall through to an in-memory identity when storage is unavailable.
    }
  }
  if (!ephemeralOwnerId) ephemeralOwnerId = createRandomOwnerId()
  return ephemeralOwnerId
}

export interface AudioDestination {
  id: string
  label: string
}

export function supportsAudioDestinationSelection(): boolean {
  if (typeof HTMLMediaElement === 'undefined') return false
  const prototype = HTMLMediaElement.prototype as unknown as { setSinkId?: unknown }
  return typeof prototype.setSinkId === 'function'
}

export async function listAudioDestinations(): Promise<AudioDestination[]> {
  if (typeof navigator === 'undefined' || !navigator.mediaDevices?.enumerateDevices) return []
  const devices = await navigator.mediaDevices.enumerateDevices()
  const seen = new Set<string>()
  const destinations: AudioDestination[] = []
  devices.forEach((device, index) => {
    if (device.kind !== 'audiooutput') return
    const id = device.deviceId || 'default'
    if (seen.has(id)) return
    seen.add(id)
    const label = device.label
      || (id === 'default' ? 'System default' : `Audio output ${index + 1}`)
    destinations.push({ id, label })
  })
  return destinations
}

/** Apply the selected output only when the browser exposes `setSinkId`. */
export async function applyAudioDestination(
  video: HTMLVideoElement,
  destinationId: string,
): Promise<void> {
  const sinkable = video as HTMLVideoElement & { setSinkId?: (id: string) => Promise<void> }
  if (destinationId === 'default') {
    if (typeof sinkable.setSinkId !== 'function') return
    try {
      await sinkable.setSinkId('')
    } catch (error) {
      throw new Error(
        `Could not select the system default audio output: ${error instanceof Error ? error.message : 'unsupported'}`,
      )
    }
    return
  }
  if (typeof sinkable.setSinkId !== 'function') {
    throw new Error('This browser does not support selecting an audio output destination.')
  }
  try {
    await sinkable.setSinkId(destinationId)
  } catch (error) {
    throw new Error(
      `Could not select audio output "${destinationId}": ${error instanceof Error ? error.message : 'unsupported'}`,
    )
  }
  const selected = sinkable as HTMLVideoElement & { sinkId?: unknown }
  if (typeof selected.sinkId === 'string' && selected.sinkId !== destinationId) {
    throw new Error(
      `Could not select audio output "${destinationId}": the browser switched to `
      + `"${selected.sinkId || 'system default'}".`,
    )
  }
}

function videoErrorMessage(video: HTMLMediaElement): string {
  const code = video.error?.code
  if (code === 1) return 'Media playback was aborted.'
  if (code === 2) return 'Direct media playback stopped because the authorized media request failed.'
  if (code === 3) return 'Media playback stopped because the media could not be decoded.'
  if (code === 4) return 'Media playback stopped because this media format is not supported.'
  return 'Media playback stopped because the browser reported a media error.'
}

function isLeaseLossStatus(status: number): boolean {
  return status >= 400 && status < 500 && status !== 408 && status !== 429
}

async function responseErrorMessage(response: Response): Promise<string> {
  let message = `${response.status} ${response.statusText}`.trim()
  try {
    const body = await response.json() as { detail?: string | { message?: string } }
    if (typeof body.detail === 'string' && body.detail) message = body.detail
    else if (body.detail && typeof body.detail === 'object' && body.detail.message) {
      message = body.detail.message
    }
  } catch {
    // Keep the HTTP status as the useful fallback.
  }
  return message
}

/**
 * Browser playback owner: bridges explicit controls, media-element observations,
 * the Rust/WASM intent reducer and the controller's exclusive owner lease.
 *
 * Confirmed state only changes on an accepted owner observation.  Stale media
 * events are dropped by removing listeners on replacement/loss and by the
 * intent core's binding-generation check.
 */
export class BrowserPlaybackOwner {
  private readonly core: MediaIntentCore
  private readonly bridge: PlaybackIntentBridge
  private readonly ownerId: string
  private readonly fetchImpl: FetchLike
  private readonly timers: PlaybackOwnerTimers
  private readonly heartbeatMs: number
  private readonly ttlMs: number
  private readonly coreSource: 'wasm' | 'mock'
  private readonly onStateChange?: (snapshot: PlaybackOwnerSnapshot) => void
  private readonly onLeaseLost?: (reason: string) => void
  private readonly onMediaError?: (message: string) => void
  private readonly statusAvailable?: () => boolean
  private readonly stopReachable?: () => boolean

  private lease: ActiveLease | null = null
  private pending: IntentOp | null = null
  private mediaElement: HTMLMediaElement | null = null
  private mediaAbort: AbortController | null = null
  private feedbackQueue: Promise<void> = Promise.resolve()
  private nextLocalGeneration = 1
  private disposed = false
  private snapshot: PlaybackOwnerSnapshot

  constructor(options: PlaybackOwnerOptions) {
    if (!options.ownerId || !options.ownerId.trim()) {
      throw new Error('A stable non-empty playback owner id is required.')
    }
    this.core = options.core
    this.bridge = new PlaybackIntentBridge(options.core)
    this.bridge.reset()
    this.ownerId = options.ownerId
    this.fetchImpl = options.fetchImpl
      ?? ((input, init) => globalThis.fetch(input, init))
    this.timers = options.timers ?? defaultTimers
    this.heartbeatMs = options.heartbeatMs ?? PLAYBACK_HEARTBEAT_MS
    this.ttlMs = options.ttlMs ?? PLAYBACK_LEASE_TTL_MS
    this.coreSource = options.coreSource ?? 'wasm'
    this.onStateChange = options.onStateChange
    this.onLeaseLost = options.onLeaseLost
    this.onMediaError = options.onMediaError
    this.statusAvailable = options.statusAvailable
    this.stopReachable = options.stopReachable
    this.snapshot = this.buildSnapshot()
  }

  getSnapshot(): PlaybackOwnerSnapshot {
    return this.snapshot
  }

  hasActiveLease(): boolean {
    return this.lease !== null && this.isLeaseInteractive(this.lease)
  }

  private isLeaseInteractive(lease: ActiveLease): boolean {
    return this.lease === lease && !lease.closing && !lease.released && !lease.invalidated
  }

  private buildSnapshot(): PlaybackOwnerSnapshot {
    const lease = this.lease
    const binding = lease && !lease.closing && !lease.invalidated
      ? {
          offerId: lease.offerId,
          encoderId: lease.encoderId,
          destinationId: lease.destinationId,
          generation: lease.generation,
          sessionId: lease.sessionId,
          ownerId: this.ownerId,
        }
      : null
    return {
      state: this.bridge.state(),
      binding,
      pending: this.pending,
      coreSource: this.coreSource,
      leaseActive: lease !== null && this.isLeaseInteractive(lease),
      leaseExpiresAt: lease && !lease.invalidated ? lease.expiresAt : null,
      serviceState: lease?.serviceState ?? null,
    }
  }

  private emit(): void {
    this.snapshot = this.buildSnapshot()
    this.onStateChange?.(this.snapshot)
  }

  private readPositionMs(): number {
    const lease = this.lease
    const video = this.mediaElement
    let position = lease?.lastPositionMs ?? 0
    if (video && Number.isFinite(video.currentTime)) {
      position = Math.max(0, Math.floor(video.currentTime * 1000))
    }
    if (!Number.isFinite(position) || position < 0) position = 0
    const max = Number.MAX_SAFE_INTEGER
    if (position > max) position = max
    if (lease) lease.lastPositionMs = position
    return position
  }

  private async releaseRefusedOpen(
    sessionId: string,
    generation: number,
    leaseToken: string,
  ): Promise<void> {
    try {
      await this.fetchImpl('/api/v1/media/playback/event', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        keepalive: true,
        body: JSON.stringify({
          session_id: sessionId,
          generation,
          lease_token: leaseToken,
          sequence: 1,
          event: 'closed',
          position_ms: 0,
        }),
      })
    } catch {
      // The server lease will expire automatically if release failed.
    }
  }

  async openLease(request: OpenPlaybackLeaseRequest): Promise<PlaybackOwnerSnapshot> {
    if (this.disposed) throw new Error('The playback owner has been disposed.')
    for (const [name, value] of [
      ['offerId', request.offerId],
      ['encoderId', request.encoderId],
      ['destinationId', request.destinationId],
    ] as const) {
      if (typeof value !== 'string' || !value.trim()) {
        throw new PlaybackLeaseError(`${name} is required to open playback ownership.`, 400)
      }
    }
    if (this.lease) {
      // The controller permits only one active lease per player owner.
      await this.closeActive('closed')
    }
    const response = await this.fetchImpl('/api/v1/media/playback/open', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        offer_id: request.offerId,
        owner_id: this.ownerId,
        encoder_id: request.encoderId,
        destination_id: request.destinationId,
      }),
    })
    if (!response.ok) {
      throw new PlaybackLeaseError(await responseErrorMessage(response), response.status)
    }
    const body = await response.json().catch(() => null) as {
      session_id?: unknown
      generation?: unknown
      lease_token?: unknown
    } | null
    const sessionId = body?.session_id
    const generation = body?.generation
    const leaseToken = body?.lease_token
    if (
      typeof sessionId !== 'string' || !sessionId
      || typeof leaseToken !== 'string' || !leaseToken
      || typeof generation !== 'number' || !Number.isSafeInteger(generation) || generation <= 0
    ) {
      throw new PlaybackLeaseError('The controller returned an invalid playback owner lease.', 502)
    }
    const localGeneration = this.nextLocalGeneration
    const binding = this.bridge.bind(localGeneration)
    if (binding.result !== INTENT_OUTCOME.BINDING_CHANGE) {
      await this.releaseRefusedOpen(sessionId, generation, leaseToken)
      throw new PlaybackLeaseError('The playback intent core refused the binding generation.', 409)
    }
    this.nextLocalGeneration += 1
    const now = this.timers.now()
    const lease: ActiveLease = {
      sessionId,
      generation,
      localGeneration,
      leaseToken,
      offerId: request.offerId,
      encoderId: request.encoderId,
      destinationId: request.destinationId,
      sequence: 0,
      confirmedSequence: 0,
      expiresAt: now + this.ttlMs,
      lastPositionMs: 0,
      closing: false,
      closingPromise: null,
      keepalive: false,
      invalidated: false,
      released: false,
      terminalConfirmed: false,
      terminalEvent: null,
      terminalPromise: null,
      heartbeatTimer: null,
      expiryTimer: null,
      serviceState: null,
    }
    this.lease = lease
    this.pending = null
    this.startHeartbeat(lease)
    this.scheduleExpiry(lease)
    this.emit()
    return this.snapshot
  }

  private startHeartbeat(lease: ActiveLease): void {
    lease.heartbeatTimer = this.timers.setInterval(() => {
      if (!this.isLeaseInteractive(lease)) return
      void this.enqueueFeedback(lease, 'heartbeat')
    }, this.heartbeatMs)
  }

  private scheduleExpiry(lease: ActiveLease): void {
    if (lease.expiryTimer !== null) {
      this.timers.clearTimeout(lease.expiryTimer)
      lease.expiryTimer = null
    }
    const delay = Math.max(0, lease.expiresAt - this.timers.now())
    lease.expiryTimer = this.timers.setTimeout(() => {
      lease.expiryTimer = null
      if (this.isLeaseInteractive(lease)) {
        this.invalidateLease(lease, 'Playback owner lease expired before heartbeat renewal.')
      }
    }, delay)
  }

  private stopTimers(lease: ActiveLease): void {
    if (lease.heartbeatTimer !== null) {
      this.timers.clearInterval(lease.heartbeatTimer)
      lease.heartbeatTimer = null
    }
    if (lease.expiryTimer !== null) {
      this.timers.clearTimeout(lease.expiryTimer)
      lease.expiryTimer = null
    }
  }

  private isFeedbackStillRelevant(lease: ActiveLease, item: FeedbackItem): boolean {
    if (lease.invalidated || this.lease !== lease) return false
    if (TERMINAL_SERVICE_EVENTS.has(item.event)) {
      // Terminal receipts are allowed after local release/close has begun, but
      // never after a replacement lease takes over the owner.
      return true
    }
    return this.isLeaseInteractive(lease)
  }

  private enqueueFeedback(
    lease: ActiveLease,
    event: ServicePlaybackEvent,
    options: { keepalive?: boolean } = {},
  ): Promise<PlaybackEventResponse | null> {
    if (lease.invalidated) return Promise.resolve(null)
    const item: FeedbackItem = {
      event,
      sequence: ++lease.sequence,
      positionMs: this.readPositionMs(),
    }
    const run = async (): Promise<PlaybackEventResponse | null> => {
      if (!this.isFeedbackStillRelevant(lease, item)) return null
      return this.sendFeedback(lease, item, options)
    }
    const task = this.feedbackQueue.then(run, run)
    this.feedbackQueue = task.then(() => undefined, () => undefined)
    return task
  }

  private async sendFeedback(
    lease: ActiveLease,
    item: FeedbackItem,
    options: { keepalive?: boolean },
  ): Promise<PlaybackEventResponse | null> {
    const sentAt = item.event === 'heartbeat' ? this.timers.now() : 0
    let response: Response
    try {
      response = await this.fetchImpl('/api/v1/media/playback/event', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        keepalive: options.keepalive === true || lease.keepalive,
        body: JSON.stringify({
          session_id: lease.sessionId,
          generation: lease.generation,
          lease_token: lease.leaseToken,
          sequence: item.sequence,
          event: item.event,
          position_ms: item.positionMs,
        }),
      })
    } catch {
      // Transient transport failure: heartbeat retry or lease expiry governs.
      return null
    }
    if (!this.isFeedbackStillRelevant(lease, item)) return null
    const isRelease = item.event === 'closed' || item.event === 'lost'
    if (!response.ok) {
      if (!isRelease && isLeaseLossStatus(response.status)) {
        const message = await responseErrorMessage(response)
        if (this.isFeedbackStillRelevant(lease, item)) {
          this.invalidateLease(
            lease,
            `Playback owner lease was rejected (HTTP ${response.status}: ${message}).`,
          )
        }
      }
      return null
    }
    let body: PlaybackEventResponse | null = null
    try {
      body = await response.json() as PlaybackEventResponse
    } catch {
      body = null
    }
    // A slow receipt from a closed, expired or replaced lease must never
    // invalidate, confirm or otherwise mutate the current binding.
    if (!this.isFeedbackStillRelevant(lease, item)) return null
    if (!body || typeof body !== 'object') {
      if (!isRelease) this.invalidateLease(lease, 'Playback owner returned an invalid event response.')
      return null
    }
    if (body.generation !== lease.generation || body.sequence !== item.sequence) {
      if (!isRelease) {
        this.invalidateLease(lease, 'Playback owner returned a stale event receipt.')
      }
      return null
    }
    lease.serviceState = typeof body.state === 'string'
      ? body.state
      : typeof body.state === 'number' ? String(body.state) : null
    if (item.event === 'heartbeat') {
      if (this.isLeaseInteractive(lease)) {
        // Expire from the heartbeat send time, never from receipt time.
        lease.expiresAt = sentAt + this.ttlMs
        this.scheduleExpiry(lease)
      }
    }
    if (TERMINAL_SERVICE_EVENTS.has(item.event)) {
      lease.released = true
      lease.terminalConfirmed = true
      this.stopTimers(lease)
      if (this.lease === lease) this.emit()
    } else if (this.lease === lease) {
      this.emit()
    }
    return body
  }

  private admissionPayload(
    lease: ActiveLease,
    operation: PlaybackAdmissionOperation,
    hasAttachedOutput: boolean,
  ): PlaybackAdmissionPayload {
    const interactive = this.lease === lease && this.isLeaseInteractive(lease)
    const bound = this.bridge.isBound()
    return {
      owner_id: this.ownerId,
      encoder_id: lease.encoderId,
      destination_id: lease.destinationId,
      session_id: lease.sessionId,
      generation: lease.generation,
      sequence: lease.confirmedSequence,
      feedback: interactive && bound,
      writer_count: interactive ? 1 : 0,
      stop_reachable: interactive && bound && hasAttachedOutput
        && this.readStopReachable(),
      status_available: interactive && bound && hasAttachedOutput
        && this.readStatusAvailable(),
      operation,
      state: playbackAdmissionState(this.bridge.state()),
    }
  }

  private readStatusAvailable(): boolean {
    if (!this.statusAvailable) return false
    try {
      return this.statusAvailable() === true
    } catch {
      return false
    }
  }

  private readStopReachable(): boolean {
    if (!this.stopReachable) return false
    try {
      return this.stopReachable() === true
    } catch {
      return false
    }
  }

  private admitControl(
    lease: ActiveLease,
    operation: PlaybackAdmissionOperation,
    video: HTMLMediaElement | null,
  ): PlaybackAdmissionResult {
    const hasAttachedOutput = this.lease === lease
      && this.isLeaseInteractive(lease)
      && this.mediaElement !== null
      && (video === null || this.mediaElement === video)
    return admitPlaybackEffect(
      this.core,
      this.admissionPayload(lease, operation, hasAttachedOutput),
    )
  }

  private stopMediaElement(video: HTMLMediaElement | null): void {
    if (!video) return
    try { video.pause() } catch { /* Media element may already be detached. */ }
    try { video.removeAttribute('src') } catch { /* Keep teardown best-effort. */ }
    try { video.load() } catch { /* Keep teardown best-effort. */ }
  }

  private invalidateLease(lease: ActiveLease, reason: string): void {
    if (lease.invalidated) return
    lease.invalidated = true
    lease.closing = true
    lease.released = true
    const isCurrent = this.lease === lease
    if (isCurrent) this.lease = null
    this.stopTimers(lease)
    if (!isCurrent) return
    const media = this.mediaElement
    this.detachMedia()
    this.bridge.unbind()
    this.pending = null
    // Expiry/loss must physically stop attached audio/video before callbacks.
    this.stopMediaElement(media)
    this.emit()
    this.onLeaseLost?.(reason)
  }

  async closeActive(
    reason: 'closed' | 'lost' = 'closed',
    options: { keepalive?: boolean } = {},
  ): Promise<void> {
    const lease = this.lease
    if (!lease) return
    if (lease.closingPromise) return lease.closingPromise
    lease.closing = true
    if (options.keepalive === true) lease.keepalive = true
    const media = this.mediaElement
    this.detachMedia()
    this.stopTimers(lease)
    this.bridge.unbind()
    this.pending = null
    this.stopMediaElement(media)
    this.emit()
    const closing = (async () => {
      try {
        if (lease.terminalPromise) {
          try {
            await lease.terminalPromise
          } catch {
            // Terminal feedback failure already handled by queue/invalidation.
          }
        }
        // Ended/failed already released the terminal session; never append a
        // second closed/lost event after a terminal observation.
        if (!lease.terminalConfirmed && !lease.invalidated && !lease.terminalEvent) {
          await this.enqueueFeedback(lease, reason, { keepalive: options.keepalive === true })
        }
      } finally {
        lease.closing = false
        if (this.lease === lease) this.lease = null
        this.emit()
      }
    })()
    lease.closingPromise = closing
    return closing
  }

  /**
   * Explicitly invalidate and release the active lease (for example when the
   * selected audio output disappears).  The session is released with `lost`
   * unless the caller explicitly requests `closed`, pending work is cancelled
   * and stale player callbacks are detached immediately.  No replay occurs.
   */
  async invalidate(
    reason: string,
    options: { keepalive?: boolean; release?: 'lost' | 'closed' } = {},
  ): Promise<void> {
    void reason
    if (this.disposed || !this.lease) return
    await this.closeActive(options.release === 'closed' ? 'closed' : 'lost', {
      keepalive: options.keepalive === true,
    })
  }

  dispose(): void {
    if (this.disposed) return
    this.disposed = true
    this.detachMedia()
    if (this.lease) void this.closeActive('closed', { keepalive: true })
  }

  private detachMedia(): void {
    this.mediaAbort?.abort()
    this.mediaAbort = null
    this.mediaElement = null
  }

  attachMedia(video: HTMLMediaElement): boolean {
    const lease = this.lease
    if (!lease || !this.isLeaseInteractive(lease)) return false
    this.detachMedia()
    const controller = new AbortController()
    this.mediaAbort = controller
    this.mediaElement = video
    const signal = controller.signal
    const guard = () => (
      !signal.aborted && this.mediaAbort === controller
      && this.lease === lease && this.isLeaseInteractive(lease)
    )
    const add = (type: string, listener: () => void) => {
      video.addEventListener(type, listener, { signal })
    }

    add('play', () => {
      if (!guard()) {
        try { video.pause() } catch { /* Player may already be detached. */ }
        return
      }
      // A play event may only follow an already-admitted owner request.
      // Native controls or another caller started playback without the gate:
      // stop the output immediately and never synthesize a request here.
      if (this.pending !== INTENT_OP.REQUEST_PLAY) {
        try { video.pause() } catch { /* Keep the bypass closed best-effort. */ }
      }
    })
    add('playing', () => {
      if (!guard()) return
      // Confirmed playback requires the pending play request admitted through
      // the runtime I2 gate. Unrequested/stale playing events are ignored.
      if (this.pending !== INTENT_OP.REQUEST_PLAY) return
      this.observeMediaEvent('playing', INTENT_OP.OBSERVED_PLAYING)
    })
    add('pause', () => {
      if (!guard() || video.ended) return
      // Only an admitted pending pause may confirm paused output. Native or
      // stale pause events are never converted into a gate-free request.
      if (this.pending !== INTENT_OP.REQUEST_PAUSE) return
      this.observeMediaEvent('paused', INTENT_OP.OBSERVED_PAUSED)
    })
    add('seeked', () => {
      if (!guard()) return
      // Seeking is an effect: only the admitted pending seek may be observed.
      if (this.pending !== INTENT_OP.REQUEST_SEEK) return
      this.observeMediaEvent('seeked', INTENT_OP.OBSERVED_SEEKED)
    })
    add('ended', () => {
      if (!guard() || !video.ended) return
      if (
        this.bridge.state() !== INTENT_STATE.PLAYING
        && this.pending !== INTENT_OP.REQUEST_PLAY
      ) return
      this.observeMediaEvent('ended', INTENT_OP.OBSERVED_ENDED)
    })
    add('error', () => {
      if (!guard() || !video.error) return
      const message = videoErrorMessage(video)
      this.observeFailure(message)
      this.onMediaError?.(message)
    })
    return true
  }

  private observeMediaEvent(
    event: 'playing' | 'paused' | 'seeked' | 'ended' | 'failed',
    op: IntentObservationOp,
  ): boolean {
    const lease = this.lease
    if (!lease || !this.isLeaseInteractive(lease)) return false
    if ((event === 'ended' || event === 'failed') && lease.terminalEvent) return false
    const dispatch = this.bridge.observe(op)
    if (dispatch.result !== INTENT_OUTCOME.OBSERVATION) return false
    lease.confirmedSequence = dispatch.sequence
    this.pending = null
    if (event === 'ended' || event === 'failed') {
      // Ended/failed are terminal for the service lease. Release locally at
      // once so controls and heartbeats stop; the terminal event is still
      // queued to tell the controller and release the server writer slot.
      lease.terminalEvent = event
      lease.released = true
      this.stopTimers(lease)
      const task = this.enqueueFeedback(lease, event)
      lease.terminalPromise = task
      if (event === 'failed') {
        const media = this.mediaElement
        this.detachMedia()
        this.stopMediaElement(media)
      }
    } else {
      void this.enqueueFeedback(lease, event)
    }
    this.emit()
    return true
  }

  /** Record a non-media-element failure (for example an HLS fatal error). */
  observeFailure(_message?: string): boolean {
    const lease = this.lease
    if (!lease || !this.isLeaseInteractive(lease) || lease.terminalEvent) return false
    const dispatch = this.bridge.observe(INTENT_OP.OBSERVED_FAILED)
    if (dispatch.result !== INTENT_OUTCOME.OBSERVATION) return false
    lease.confirmedSequence = dispatch.sequence
    this.pending = null
    lease.terminalEvent = 'failed'
    lease.released = true
    this.stopTimers(lease)
    const task = this.enqueueFeedback(lease, 'failed')
    lease.terminalPromise = task
    const media = this.mediaElement
    this.detachMedia()
    // HLS/processing failure must physically stop output and cancel stale
    // player callbacks before notifying observers.
    this.stopMediaElement(media)
    this.emit()
    return true
  }

  private requireControlLease(): ActiveLease | null {
    const lease = this.lease
    return lease && this.isLeaseInteractive(lease) ? lease : null
  }

  async requestPlay(
    video: HTMLMediaElement | null = this.mediaElement,
    options: {
      operation?: 'play' | 'resume'
      /** Effectful preparation (for example initial seek/HLS load) runs only after admission. */
      beforePlay?: () => void | Promise<void>
    } = {},
  ): Promise<PlaybackControlResult> {
    const lease = this.requireControlLease()
    if (!lease) {
      return { accepted: false, result: INTENT_OUTCOME.REFUSED, sequence: 0, reason: 'No active playback owner lease.' }
    }
    if (!video) {
      return { accepted: false, result: INTENT_OUTCOME.REFUSED, sequence: 0, reason: 'The video element is unavailable.' }
    }
    const admission = this.admitControl(lease, options.operation ?? 'play', video)
    if (!admission.admitted) {
      return {
        accepted: false,
        result: INTENT_OUTCOME.REFUSED,
        sequence: 0,
        reason: admission.reason ?? 'Playback admission refused the play request.',
      }
    }
    const dispatch = this.bridge.request(INTENT_OP.REQUEST_PLAY)
    if (dispatch.result !== INTENT_OUTCOME.PENDING_ACTION) {
      return {
        accepted: false, result: dispatch.result, sequence: dispatch.sequence,
        reason: 'The playback owner refused the play request.',
      }
    }
    this.pending = INTENT_OP.REQUEST_PLAY
    this.emit()
    try {
      if (options.beforePlay) await options.beforePlay()
      await video.play()
      return { accepted: true, result: dispatch.result, sequence: dispatch.sequence }
    } catch (error) {
      return {
        accepted: true,
        result: dispatch.result,
        sequence: dispatch.sequence,
        error: error instanceof Error ? error.message : 'The browser could not start playback.',
      }
    }
  }

  requestPause(video: HTMLMediaElement | null = this.mediaElement): PlaybackControlResult {
    const lease = this.requireControlLease()
    if (!lease) {
      return { accepted: false, result: INTENT_OUTCOME.REFUSED, sequence: 0, reason: 'No active playback owner lease.' }
    }
    if (!video) {
      return { accepted: false, result: INTENT_OUTCOME.REFUSED, sequence: 0, reason: 'The video element is unavailable.' }
    }
    const admission = this.admitControl(lease, 'pause', video)
    if (!admission.admitted) {
      return {
        accepted: false,
        result: INTENT_OUTCOME.REFUSED,
        sequence: 0,
        reason: admission.reason ?? 'Playback admission refused the pause request.',
      }
    }
    const dispatch = this.bridge.request(INTENT_OP.REQUEST_PAUSE)
    if (dispatch.result !== INTENT_OUTCOME.PENDING_ACTION) {
      return {
        accepted: false, result: dispatch.result, sequence: dispatch.sequence,
        reason: 'The playback owner refused the pause request.',
      }
    }
    this.pending = INTENT_OP.REQUEST_PAUSE
    this.emit()
    video.pause()
    return { accepted: true, result: dispatch.result, sequence: dispatch.sequence }
  }

  requestSeek(video: HTMLMediaElement | null, seconds: number): PlaybackControlResult {
    const lease = this.requireControlLease()
    if (!lease) {
      return { accepted: false, result: INTENT_OUTCOME.REFUSED, sequence: 0, reason: 'No active playback owner lease.' }
    }
    if (!video) {
      return { accepted: false, result: INTENT_OUTCOME.REFUSED, sequence: 0, reason: 'The video element is unavailable.' }
    }
    if (!Number.isFinite(seconds) || seconds < 0) {
      return { accepted: false, result: INTENT_OUTCOME.REFUSED, sequence: 0, reason: 'The seek position is invalid.' }
    }
    const admission = this.admitControl(lease, 'seek', video)
    if (!admission.admitted) {
      return {
        accepted: false,
        result: INTENT_OUTCOME.REFUSED,
        sequence: 0,
        reason: admission.reason ?? 'Playback admission refused the seek request.',
      }
    }
    const target = Number.isFinite(video.duration) && video.duration > 0
      ? Math.min(seconds, video.duration)
      : seconds
    const dispatch = this.bridge.request(INTENT_OP.REQUEST_SEEK)
    if (dispatch.result !== INTENT_OUTCOME.PENDING_ACTION) {
      return {
        accepted: false, result: dispatch.result, sequence: dispatch.sequence,
        reason: 'The playback owner refused the seek request.',
      }
    }
    this.pending = INTENT_OP.REQUEST_SEEK
    this.emit()
    video.currentTime = target
    return { accepted: true, result: dispatch.result, sequence: dispatch.sequence }
  }

  requestStop(): PlaybackControlResult {
    const lease = this.requireControlLease()
    if (!lease) {
      return { accepted: false, result: INTENT_OUTCOME.REFUSED, sequence: 0, reason: 'No active playback owner lease.' }
    }
    // Explicit stop and teardown are always safe: inspect the gate for audit,
    // but a refusal or missing admission export never blocks stopping.
    this.admitControl(lease, 'stop', null)
    const dispatch = this.bridge.request(INTENT_OP.REQUEST_STOP)
    if (dispatch.result !== INTENT_OUTCOME.PENDING_ACTION) {
      return {
        accepted: false, result: dispatch.result, sequence: dispatch.sequence,
        reason: 'The playback owner refused the stop request.',
      }
    }
    this.pending = INTENT_OP.REQUEST_STOP
    this.emit()
    return { accepted: true, result: dispatch.result, sequence: dispatch.sequence }
  }
}
