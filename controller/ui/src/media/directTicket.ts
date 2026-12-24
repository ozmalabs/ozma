// Bounded renewal for direct-playback content tickets.
//
// The controller sets a short-lived path-scoped HttpOnly cookie when MediaPage
// POSTs to `/api/v1/media/offers/<offer>/content-ticket`.  This helper renews
// that cookie before it expires while a direct-playback owner remains active.
// Every response is validated as the exact same-origin content endpoint for the
// selected offer.  Any denial, malformed response, timeout or missed expiry
// fails closed through `onFailure`; cleanup clears timers and aborts the
// in-flight request.

import type { FetchLike } from './intentCore'
import { encodePathSegment, validateDirectContentUrl } from './playbackUrls'

// Load the shared authenticated REST helper only when renewal actually runs.
// This keeps the media module importable in Node tests and ensures the default
// path still uses apiFetch (bearer injection and 401 handling).
async function defaultApiFetch(input: string, init?: RequestInit): Promise<Response> {
  const { apiFetch } = await import('../api/client')
  return await apiFetch(input, init)
}

/** Renew at 75% of the ticket lifetime, leaving 25% as a bounded window. */
export const DIRECT_TICKET_RENEWAL_RATIO = 0.75
/** A renewal request must settle before the current ticket expires. */
export const DIRECT_TICKET_REQUEST_TIMEOUT_RATIO = 0.8
/** Largest ticket lifetime that fits in one browser setTimeout delay. */
export const MAX_DIRECT_TICKET_LIFETIME_MS = 2_147_483_647

export interface DirectTicketRenewalTimers {
  setTimeout(callback: () => void, ms: number): unknown
  clearTimeout(handle: unknown): void
  now(): number
}

export interface StartDirectTicketRenewalOptions {
  offerId: string
  /** Lifetime of the ticket already obtained by the caller, in seconds. */
  expiresIn: number
  /** Ownership/session-generation check; false ends renewal without failure. */
  active: () => boolean
  /** Clears the current media; invoked at most once for a terminal failure. */
  onFailure: (reason: string) => void
  fetchImpl?: FetchLike
  /** Injectable clock/timers for deterministic tests. */
  timers?: DirectTicketRenewalTimers
  /** Base URL used to revalidate the response content URL. */
  baseUrl?: string
  /**
   * Estimated start time of the request that issued the initial ticket.
   * Defaults to the current timer value.
   */
  issuedAtMs?: number
}

const defaultTimers: DirectTicketRenewalTimers = {
  setTimeout: (callback, ms) => globalThis.setTimeout(callback, ms),
  clearTimeout: handle => globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>),
  now: () => Date.now(),
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === 'object' && !Array.isArray(value)
}

function isPositiveFinite(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value) && value > 0
}

function boundedLifetimeMs(seconds: unknown): number | null {
  if (!isPositiveFinite(seconds)) return null
  const lifetimeMs = seconds * 1000
  if (
    !Number.isFinite(lifetimeMs)
    || lifetimeMs <= 0
    || lifetimeMs > MAX_DIRECT_TICKET_LIFETIME_MS
  ) return null
  return lifetimeMs
}

/**
 * Start bounded renewal of one direct-playback content ticket and return an
 * idempotent cleanup function that clears every timer and aborts any in-flight
 * request without invoking `onFailure`.
 */
export function startDirectTicketRenewal(
  options: StartDirectTicketRenewalOptions,
): () => void {
  const { offerId, expiresIn, active, onFailure, baseUrl } = options
  const fetchImpl: FetchLike = options.fetchImpl ?? defaultApiFetch
  const timers = options.timers ?? defaultTimers

  let stopped = false
  let failed = false
  let inFlight = false
  let renewalTimer: unknown = null
  let requestTimer: unknown = null
  let requestController: AbortController | null = null
  let expiresAt = 0

  const clearRenewalTimer = (): void => {
    if (renewalTimer === null) return
    const handle = renewalTimer
    renewalTimer = null
    timers.clearTimeout(handle)
  }

  const clearRequestTimer = (): void => {
    if (requestTimer === null) return
    const handle = requestTimer
    requestTimer = null
    timers.clearTimeout(handle)
  }

  const abortRequest = (): void => {
    const controller = requestController
    requestController = null
    if (controller && !controller.signal.aborted) controller.abort()
  }

  const stopWithoutFailure = (): void => {
    if (stopped) return
    stopped = true
    clearRenewalTimer()
    clearRequestTimer()
    abortRequest()
    inFlight = false
  }

  const fail = (reason: string): void => {
    if (stopped || failed) return
    let stillActive = false
    try {
      stillActive = active() === true
    } catch {
      stillActive = false
    }
    if (!stillActive) {
      stopWithoutFailure()
      return
    }
    failed = true
    stopped = true
    clearRenewalTimer()
    clearRequestTimer()
    const controller = requestController
    requestController = null
    inFlight = false
    if (controller && !controller.signal.aborted) controller.abort()
    try {
      onFailure(reason)
    } catch {
      // The media owner's failure handler must not resurrect renewal.
    }
  }

  /** Returns false (and silently stops) when the owner generation changed. */
  const ownerActive = (): boolean => {
    if (stopped || failed) return false
    let result = false
    try {
      result = active() === true
    } catch {
      result = false
    }
    if (!result) {
      stopWithoutFailure()
      return false
    }
    return true
  }

  let requestPath = ''
  try {
    if (typeof offerId !== 'string' || offerId.trim().length === 0) {
      throw new Error('missing offer identity')
    }
    requestPath = `/api/v1/media/offers/${encodePathSegment(offerId)}/content-ticket`
  } catch {
    fail('Direct media ticket renewal offer identity is malformed.')
    return stopWithoutFailure
  }

  if (boundedLifetimeMs(expiresIn) === null) {
    fail('Direct media ticket renewal expiry is malformed.')
    return stopWithoutFailure
  }

  const installTicket = (
    issuedAtMs: number,
    lifetimeSeconds: number,
    now: number,
  ): void => {
    if (stopped || failed) return
    if (!ownerActive()) return
    const lifetimeMs = boundedLifetimeMs(lifetimeSeconds)
    if (lifetimeMs === null) {
      fail('Direct media ticket renewal expiry is malformed.')
      return
    }
    if (!Number.isFinite(issuedAtMs) || !Number.isFinite(now)) {
      fail('Direct media ticket renewal clock is malformed.')
      return
    }
    const ticketExpiresAt = issuedAtMs + lifetimeMs
    if (!Number.isFinite(ticketExpiresAt)) {
      fail('Direct media ticket renewal expiry is malformed.')
      return
    }
    const remaining = ticketExpiresAt - now
    if (remaining <= 1) {
      fail('Direct media ticket renewal expired before renewal.')
      return
    }
    const renewalAt = issuedAtMs + Math.floor(lifetimeMs * DIRECT_TICKET_RENEWAL_RATIO)
    let delay = renewalAt - now
    if (!Number.isFinite(delay)) {
      fail('Direct media ticket renewal clock is malformed.')
      return
    }
    if (delay <= 0) delay = 1
    if (delay >= remaining) delay = Math.max(1, remaining - 1)
    if (delay > MAX_DIRECT_TICKET_LIFETIME_MS) {
      fail('Direct media ticket renewal expiry is malformed.')
      return
    }
    expiresAt = ticketExpiresAt
    clearRenewalTimer()
    renewalTimer = timers.setTimeout(() => {
      renewalTimer = null
      void renew()
    }, delay)
  }

  const renew = async (): Promise<void> => {
    if (stopped || failed) return
    if (!ownerActive()) return
    if (inFlight) return
    const sentAt = timers.now()
    if (!Number.isFinite(sentAt) || sentAt >= expiresAt) {
      fail('Direct media ticket renewal expired before renewal.')
      return
    }
    const remaining = expiresAt - sentAt
    if (remaining <= 1) {
      fail('Direct media ticket renewal expired before renewal.')
      return
    }

    inFlight = true
    const controller = new AbortController()
    requestController = controller
    const timeoutMs = Math.max(
      1,
      Math.min(
        Math.floor(remaining * DIRECT_TICKET_REQUEST_TIMEOUT_RATIO),
        remaining - 1,
      ),
    )
    requestTimer = timers.setTimeout(() => {
      requestTimer = null
      if (requestController !== controller) return
      fail('Direct media ticket renewal timed out before ticket expiry.')
    }, timeoutMs)

    const isCurrent = (): boolean =>
      !stopped && !failed && requestController === controller

    try {
      const response = await fetchImpl(requestPath, {
        method: 'POST',
        credentials: 'same-origin',
        redirect: 'error',
        signal: controller.signal,
      })
      if (!isCurrent()) return
      if (!ownerActive()) return
      if (!response || typeof response !== 'object') {
        fail('Direct media ticket renewal returned a malformed response.')
        return
      }
      if (!response.ok) {
        fail(`Direct media ticket renewal denied (HTTP ${response.status}).`)
        return
      }

      let payload: unknown
      try {
        payload = await response.json()
      } catch {
        if (!isCurrent()) return
        if (!ownerActive()) return
        fail('Direct media ticket renewal returned a malformed ticket response.')
        return
      }
      if (!isCurrent()) return
      if (!ownerActive()) return

      if (
        !isRecord(payload)
        || typeof payload.content_url !== 'string'
        || !isPositiveFinite(payload.expires_in)
      ) {
        fail('Direct media ticket renewal returned a malformed ticket.')
        return
      }

      try {
        validateDirectContentUrl(payload.content_url, offerId, baseUrl)
      } catch (error) {
        const detail = error instanceof Error && error.message ? ` ${error.message}` : ''
        fail(`Direct media ticket renewal returned a malformed ticket URL.${detail}`)
        return
      }

      const newLifetimeMs = boundedLifetimeMs(payload.expires_in)
      if (newLifetimeMs === null) {
        fail('Direct media ticket renewal returned a malformed ticket expiry.')
        return
      }

      const completedAt = timers.now()
      if (!Number.isFinite(completedAt) || completedAt >= expiresAt) {
        fail('Direct media ticket renewal expired before the response completed.')
        return
      }
      // The replacement ticket's lifetime began no later than when the request
      // was sent.  Its renewal schedule and expiry must be anchored there so
      // response latency cannot extend the ticket's usable lifetime.
      const replacementExpiresAt = sentAt + newLifetimeMs
      if (!Number.isFinite(replacementExpiresAt) || completedAt >= replacementExpiresAt) {
        fail('Direct media ticket renewal returned an expired ticket; its lifetime was consumed before completion.')
        return
      }
      if (!isCurrent()) return

      clearRequestTimer()
      requestController = null
      inFlight = false
      installTicket(sentAt, payload.expires_in, completedAt)
    } catch (error) {
      if (!isCurrent()) return
      if (!ownerActive()) return
      const detail = error instanceof Error && error.message ? ` ${error.message}` : ''
      fail(`Direct media ticket renewal failed.${detail}`)
    } finally {
      if (requestController === controller) {
        requestController = null
        inFlight = false
        clearRequestTimer()
      }
    }
  }

  const initialNow = timers.now()
  if (!Number.isFinite(initialNow)) {
    fail('Direct media ticket renewal clock is malformed.')
    return stopWithoutFailure
  }
  const initialIssuedAt = options.issuedAtMs === undefined
    ? initialNow
    : options.issuedAtMs
  if (!Number.isFinite(initialIssuedAt) || initialIssuedAt > initialNow) {
    fail('Direct media ticket renewal issue time is malformed.')
    return stopWithoutFailure
  }
  installTicket(initialIssuedAt, expiresIn, initialNow)
  return stopWithoutFailure
}
