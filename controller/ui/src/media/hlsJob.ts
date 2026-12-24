// Same-origin client flow for asynchronous HLS packaging jobs.
//
// The HLS POST asks for `Prefer: respond-async`.  Legacy 200/201 responses are
// still accepted as a complete session.  A 202 response carries a job id and
// the exact same-origin status path `/api/v1/media/hls-jobs/<id>`, which is
// polled with bounded exponential backoff until a 200 normal session or the
// deadline/abort signal.  Authentication is only ever sent through the
// same-origin relative status path produced by validation, never to a URL
// supplied by an untrusted response.

import type { FetchLike } from './intentCore'
import { encodePathSegment } from './playbackUrls'

export const HLS_JOB_PATH_PREFIX = '/api/v1/media/hls-jobs/'
export const HLS_JOB_DEADLINE_MS = 120_000
export const HLS_JOB_INITIAL_DELAY_MS = 250
export const HLS_JOB_MAX_DELAY_MS = 2_000
export const HLS_JOB_BACKOFF_FACTOR = 1.5

export interface HlsVariant {
  name: string
  height: number
}

export interface HlsSessionResponse {
  session_id: string
  master_url: string
  expires_at: string
  variants: HlsVariant[]
  audio_stream_index: number | null
  audio_language: string | null
  subtitle_stream_index: number | null
  subtitle_language: string | null
  subtitle_kind: string | null
}

export interface HlsJobAccepted {
  job_id: string
  status_url: string
}

export interface HlsJobTimers {
  setTimeout(callback: () => void, ms: number): unknown
  clearTimeout(handle: unknown): void
  now(): number
}

export interface PreparedHlsSession {
  session: HlsSessionResponse
  usedAsyncJob: boolean
  jobId: string | null
}

export interface PrepareHlsSessionOptions {
  fetchImpl: FetchLike
  postPath: string
  body: unknown
  signal?: AbortSignal
  timers?: HlsJobTimers
  deadlineMs?: number
  initialDelayMs?: number
  maxDelayMs?: number
  baseUrl?: string
  onProgress?: (message: string) => void
}

const defaultTimers: HlsJobTimers = {
  setTimeout: (callback, ms) => globalThis.setTimeout(callback, ms),
  clearTimeout: handle => globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>),
  now: () => Date.now(),
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === 'object' && !Array.isArray(value)
}

function isNonEmptyString(value: unknown): value is string {
  return typeof value === 'string' && value.trim().length > 0
}

function isNullableString(value: unknown): value is string | null {
  return value === null || value === undefined || typeof value === 'string'
}

function isNullableIndex(value: unknown): value is number | null {
  return value === null || value === undefined
    || (typeof value === 'number' && Number.isSafeInteger(value) && value >= 0)
}

function defaultBaseUrl(): string {
  const href = (globalThis as { location?: { href?: string } }).location?.href
  return href ?? 'http://localhost/'
}

function createAbortError(): Error {
  const error = new Error('HLS preparation was cancelled.')
  error.name = 'AbortError'
  return error
}

export function isHlsJobAbortError(error: unknown): boolean {
  return error instanceof Error && error.name === 'AbortError'
}

function throwIfAborted(signal?: AbortSignal): void {
  if (signal?.aborted) throw createAbortError()
}

export function parseHlsSessionResponse(value: unknown): HlsSessionResponse | null {
  if (!isRecord(value)) return null
  if (
    !isNonEmptyString(value.session_id)
    || !isNonEmptyString(value.master_url)
    || !isNonEmptyString(value.expires_at)
    || !Array.isArray(value.variants)
    || !isNullableIndex(value.audio_stream_index)
    || !isNullableString(value.audio_language)
    || !isNullableIndex(value.subtitle_stream_index)
    || !isNullableString(value.subtitle_language)
    || !isNullableString(value.subtitle_kind)
  ) return null
  const variants: HlsVariant[] = []
  for (const item of value.variants) {
    if (
      !isRecord(item) || !isNonEmptyString(item.name)
      || typeof item.height !== 'number' || !Number.isFinite(item.height)
      || item.height < 0
    ) return null
    variants.push({ name: item.name, height: item.height })
  }
  return {
    session_id: value.session_id,
    master_url: value.master_url,
    expires_at: value.expires_at,
    variants,
    audio_stream_index: value.audio_stream_index ?? null,
    audio_language: value.audio_language ?? null,
    subtitle_stream_index: value.subtitle_stream_index ?? null,
    subtitle_language: value.subtitle_language ?? null,
    subtitle_kind: value.subtitle_kind ?? null,
  }
}

export function parseHlsJobAccepted(value: unknown): HlsJobAccepted | null {
  if (!isRecord(value)) return null
  if (
    !isNonEmptyString(value.job_id)
    || value.job_id.length > 256
    || /[\u0000-\u001f\u007f/\\?#\s]/.test(value.job_id)
    || !isNonEmptyString(value.status_url)
  ) return null
  return { job_id: value.job_id, status_url: value.status_url }
}

/**
 * Validate that `statusUrl` identifies exactly the given job on the current
 * origin.  Returns the canonical relative status path, or null for foreign
 * origins, credentials, queries, fragments, path tricks or mismatched ids.
 */
export function validateHlsJobStatusPath(
  statusUrl: string,
  jobId: string,
  baseUrl: string = defaultBaseUrl(),
): string | null {
  if (
    typeof statusUrl !== 'string' || typeof jobId !== 'string'
    || statusUrl.length === 0 || statusUrl.length > 512
    || jobId.length === 0 || jobId.length > 256
    || /[\u0000-\u001f\u007f\\\s]/.test(statusUrl)
    || /[\u0000-\u001f\u007f/\\?#\s]/.test(jobId)
  ) return null
  const expectedPath = `${HLS_JOB_PATH_PREFIX}${encodePathSegment(jobId)}`
  let base: URL
  let parsed: URL
  try {
    base = new URL(baseUrl)
    parsed = new URL(statusUrl, base)
  } catch {
    return null
  }
  if (
    (base.protocol !== 'http:' && base.protocol !== 'https:')
    || (parsed.protocol !== 'http:' && parsed.protocol !== 'https:')
    || parsed.origin !== base.origin
    || parsed.username || parsed.password
    || parsed.search || parsed.hash
    || parsed.pathname !== expectedPath
  ) return null
  return expectedPath
}

async function responseErrorMessage(response: Response): Promise<string> {
  let message = `HLS preparation failed (HTTP ${response.status}${response.statusText ? ` ${response.statusText}` : ''}).`
  try {
    const body = await response.json() as { detail?: string | { message?: string } }
    if (typeof body.detail === 'string' && body.detail.trim()) {
      message = `${message} ${body.detail.trim().slice(0, 300)}`
    } else if (
      body.detail && typeof body.detail === 'object'
      && typeof body.detail.message === 'string' && body.detail.message.trim()
    ) {
      message = `${message} ${body.detail.message.trim().slice(0, 300)}`
    }
  } catch {
    // Keep the status-only fallback.
  }
  return message
}

function sleep(
  ms: number,
  signal: AbortSignal | undefined,
  timers: HlsJobTimers,
): Promise<void> {
  throwIfAborted(signal)
  if (ms <= 0) return Promise.resolve()
  return new Promise((resolve, reject) => {
    let settled = false
    const onAbort = () => {
      if (settled) return
      settled = true
      timers.clearTimeout(handle)
      reject(createAbortError())
    }
    const handle = timers.setTimeout(() => {
      if (settled) return
      settled = true
      signal?.removeEventListener('abort', onAbort)
      resolve()
    }, ms)
    signal?.addEventListener('abort', onAbort, { once: true })
  })
}

async function boundedFetch(
  fetchImpl: FetchLike,
  path: string,
  init: RequestInit,
  signal: AbortSignal | undefined,
  deadlineAt: number,
  timers: HlsJobTimers,
): Promise<Response> {
  throwIfAborted(signal)
  const remaining = deadlineAt - timers.now()
  if (remaining <= 0) throw new Error('HLS preparation timed out.')
  const controller = new AbortController()
  const onAbort = () => controller.abort()
  if (signal) {
    if (signal.aborted) controller.abort()
    else signal.addEventListener('abort', onAbort, { once: true })
  }
  const timer = timers.setTimeout(() => controller.abort(), remaining)
  try {
    const response = await fetchImpl(path, { ...init, signal: controller.signal })
    throwIfAborted(signal)
    if (controller.signal.aborted && !signal?.aborted) {
      throw new Error('HLS preparation timed out.')
    }
    return response
  } catch (error) {
    if (signal?.aborted) throw createAbortError()
    if (controller.signal.aborted) throw new Error('HLS preparation timed out.')
    throw error
  } finally {
    timers.clearTimeout(timer)
    signal?.removeEventListener('abort', onAbort)
  }
}

async function readSessionResponse(response: Response): Promise<HlsSessionResponse> {
  let payload: unknown
  try {
    payload = await response.json()
  } catch {
    throw new Error('HLS preparation returned an invalid session response.')
  }
  const session = parseHlsSessionResponse(payload)
  if (!session) throw new Error('HLS preparation returned an invalid session response.')
  return session
}

/**
 * Submit one HLS packaging request and, if the server answers 202, poll the
 * validated same-origin status path with bounded backoff and a deadline.
 * Only one POST is ever sent.
 */
export async function prepareHlsSession(
  options: PrepareHlsSessionOptions,
): Promise<PreparedHlsSession> {
  const {
    fetchImpl,
    postPath,
    body,
    signal,
    onProgress,
    baseUrl,
  } = options
  const timers = options.timers ?? defaultTimers
  const deadlineMs = options.deadlineMs ?? HLS_JOB_DEADLINE_MS
  const initialDelayMs = options.initialDelayMs ?? HLS_JOB_INITIAL_DELAY_MS
  const maxDelayMs = options.maxDelayMs ?? HLS_JOB_MAX_DELAY_MS
  if (
    !Number.isFinite(deadlineMs) || deadlineMs <= 0
    || !Number.isFinite(initialDelayMs) || initialDelayMs < 0
    || !Number.isFinite(maxDelayMs) || maxDelayMs <= 0
  ) {
    throw new Error('HLS preparation bounds are invalid.')
  }
  if (typeof postPath !== 'string' || !postPath.startsWith('/api/v1/media/')) {
    throw new Error('HLS preparation request path is invalid.')
  }
  throwIfAborted(signal)
  const deadlineAt = timers.now() + deadlineMs
  onProgress?.('Preparing HLS stream…')

  const response = await boundedFetch(
    fetchImpl,
    postPath,
    {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Prefer: 'respond-async',
      },
      body: JSON.stringify(body),
      credentials: 'same-origin',
      redirect: 'error',
    },
    signal,
    deadlineAt,
    timers,
  )
  throwIfAborted(signal)

  if (response.status === 200 || response.status === 201) {
    return {
      session: await readSessionResponse(response),
      usedAsyncJob: false,
      jobId: null,
    }
  }
  if (response.status !== 202) {
    throw new Error(await responseErrorMessage(response))
  }

  let accepted: unknown
  try {
    accepted = await response.json()
  } catch {
    throw new Error('HLS preparation returned an invalid asynchronous job response.')
  }
  const job = parseHlsJobAccepted(accepted)
  if (!job) {
    throw new Error('HLS preparation returned an invalid asynchronous job response.')
  }
  const statusPath = validateHlsJobStatusPath(job.status_url, job.job_id, baseUrl)
  if (!statusPath) {
    throw new Error('HLS job status URL was rejected by the same-origin safety check.')
  }

  let delay = initialDelayMs
  let attempt = 0
  for (;;) {
    throwIfAborted(signal)
    const remaining = deadlineAt - timers.now()
    if (remaining <= 0) throw new Error('HLS preparation timed out.')
    await sleep(Math.min(delay, remaining), signal, timers)
    throwIfAborted(signal)
    if (timers.now() >= deadlineAt) throw new Error('HLS preparation timed out.')
    attempt += 1
    onProgress?.(`Preparing HLS stream… (job ${job.job_id}, poll ${attempt})`)
    const poll = await boundedFetch(
      fetchImpl,
      statusPath,
      {
        method: 'GET',
        headers: { Accept: 'application/json' },
        credentials: 'same-origin',
        redirect: 'error',
      },
      signal,
      deadlineAt,
      timers,
    )
    throwIfAborted(signal)
    if (poll.status === 202) {
      delay = Math.min(maxDelayMs, Math.max(1, Math.ceil(delay * HLS_JOB_BACKOFF_FACTOR)))
      continue
    }
    if (poll.status === 200) {
      return {
        session: await readSessionResponse(poll),
        usedAsyncJob: true,
        jobId: job.job_id,
      }
    }
    throw new Error(await responseErrorMessage(poll))
  }
}
