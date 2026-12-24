// Shared browser-side binding for the Rust `ozma-media-intent` WASM core.
//
// The reducer owns no media and performs no I/O.  It records the active binding
// generation, ordered requests and owner observations so the browser player can
// refuse stale events and avoid optimistic confirmation.

export const INTENT_OP = {
  BIND: 1,
  UNBIND: 2,
  REQUEST_PLAY: 3,
  REQUEST_PAUSE: 4,
  REQUEST_SEEK: 5,
  REQUEST_STOP: 6,
  OBSERVED_PLAYING: 7,
  OBSERVED_PAUSED: 8,
  OBSERVED_SEEKED: 9,
  OBSERVED_ENDED: 10,
  OBSERVED_FAILED: 11,
} as const

export type IntentOp = (typeof INTENT_OP)[keyof typeof INTENT_OP]
export type IntentRequestOp =
  | typeof INTENT_OP.REQUEST_PLAY
  | typeof INTENT_OP.REQUEST_PAUSE
  | typeof INTENT_OP.REQUEST_SEEK
  | typeof INTENT_OP.REQUEST_STOP
export type IntentObservationOp =
  | typeof INTENT_OP.OBSERVED_PLAYING
  | typeof INTENT_OP.OBSERVED_PAUSED
  | typeof INTENT_OP.OBSERVED_SEEKED
  | typeof INTENT_OP.OBSERVED_ENDED
  | typeof INTENT_OP.OBSERVED_FAILED

export const INTENT_OUTCOME = {
  REFUSED: 0,
  PENDING_ACTION: 1,
  OBSERVATION: 2,
  BINDING_CHANGE: 3,
} as const

export type IntentOutcome = (typeof INTENT_OUTCOME)[keyof typeof INTENT_OUTCOME]

export const INTENT_STATE = {
  UNKNOWN: 0,
  READY: 1,
  PLAYING: 2,
  PAUSED: 3,
  ENDED: 4,
  FAILED: 5,
} as const

export type IntentState = (typeof INTENT_STATE)[keyof typeof INTENT_STATE]

export const INTENT_STATE_LABELS: Record<IntentState, string> = {
  [INTENT_STATE.UNKNOWN]: 'Unknown',
  [INTENT_STATE.READY]: 'Ready',
  [INTENT_STATE.PLAYING]: 'Playing',
  [INTENT_STATE.PAUSED]: 'Paused',
  [INTENT_STATE.ENDED]: 'Ended',
  [INTENT_STATE.FAILED]: 'Failed',
}

export interface MediaIntentCore {
  reset(): void
  dispatch(op: number, generation: number, sequence: number): number
  state(): number
  /**
   * Raw WASM export `admission_buffer() -> offset` for a writable 4096-byte
   * admission window.  Optional only so tests can inject a deliberately
   * incomplete core; the playback gate fails closed when it is absent.
   */
  admissionBuffer?(): number
  /** Raw WASM export `admit_playback_json(len) -> 1 admitted else 0`. */
  admitPlaybackJson?(length: number): number
  /** Write UTF-8 bytes into exported WASM memory at an absolute offset. */
  writeMemory?(offset: number, bytes: Uint8Array): boolean
}

export type FetchLike = (input: string, init?: RequestInit) => Promise<Response>

export function normalizeIntentState(value: number): IntentState {
  switch (value) {
    case INTENT_STATE.READY:
    case INTENT_STATE.PLAYING:
    case INTENT_STATE.PAUSED:
    case INTENT_STATE.ENDED:
    case INTENT_STATE.FAILED:
      return value
    default:
      return INTENT_STATE.UNKNOWN
  }
}

export function normalizeIntentOutcome(value: number): IntentOutcome {
  switch (value) {
    case INTENT_OUTCOME.PENDING_ACTION:
    case INTENT_OUTCOME.OBSERVATION:
    case INTENT_OUTCOME.BINDING_CHANGE:
      return value
    default:
      return INTENT_OUTCOME.REFUSED
  }
}

function appBaseUrl(): string {
  const value = import.meta.env?.BASE_URL
  return typeof value === 'string' && value.length > 0 ? value : '/'
}

/** Controller UI is served under `/ui/`, so Vite's BASE_URL yields `/ui/media-intent.wasm`. */
export function mediaIntentWasmUrl(baseUrl: string = appBaseUrl()): string {
  return `${baseUrl.endsWith('/') ? baseUrl : `${baseUrl}/`}media-intent.wasm`
}

export interface LoadMediaIntentOptions {
  url?: string
  fetchImpl?: FetchLike
}

interface WasmExports {
  reset?: unknown
  dispatch?: unknown
  state?: unknown
  memory?: unknown
  admission_buffer?: unknown
  admit_playback_json?: unknown
}

export async function loadMediaIntentCore(
  options: LoadMediaIntentOptions = {},
): Promise<MediaIntentCore> {
  const url = options.url ?? mediaIntentWasmUrl()
  const fetchImpl = options.fetchImpl ?? fetch
  const response = await fetchImpl(url, { credentials: 'same-origin' })
  if (!response.ok) {
    throw new Error(`Unable to load media-intent WASM core (${response.status} ${response.statusText}).`)
  }
  const bytes = await response.arrayBuffer()
  if (bytes.byteLength === 0) throw new Error('The media-intent WASM core is empty.')
  const instantiated = await WebAssembly.instantiate(bytes, {})
  const exports = instantiated.instance.exports as WasmExports
  const memory = exports.memory as { buffer?: unknown } | undefined
  if (
    typeof exports.reset !== 'function' || typeof exports.dispatch !== 'function'
    || typeof exports.state !== 'function' || typeof exports.admission_buffer !== 'function'
    || typeof exports.admit_playback_json !== 'function'
    || !memory || typeof memory !== 'object' || !(memory.buffer instanceof ArrayBuffer)
  ) {
    throw new Error(
      'The media-intent WASM core does not export memory, reset, dispatch, state, '
      + 'admission_buffer and admit_playback_json.',
    )
  }
  const wasm = exports as {
    memory: { buffer: ArrayBuffer }
    reset: () => void
    dispatch: (op: number, generation: number, sequence: number) => number
    state: () => number
    admission_buffer: () => number
    admit_playback_json: (length: number) => number
  }
  const writeMemory = (offset: number, bytes: Uint8Array): boolean => {
    if (
      !Number.isSafeInteger(offset) || offset < 0
      || !(bytes instanceof Uint8Array)
      || bytes.byteLength > 4096
    ) return false
    const buffer = wasm.memory.buffer
    if (!(buffer instanceof ArrayBuffer) || offset + bytes.byteLength > buffer.byteLength) {
      return false
    }
    try {
      new Uint8Array(buffer, offset, bytes.byteLength).set(bytes)
      return true
    } catch {
      return false
    }
  }
  return {
    reset: () => wasm.reset(),
    dispatch: (op, generation, sequence) => normalizeIntentOutcome(Number(wasm.dispatch(op, generation, sequence))),
    state: () => normalizeIntentState(Number(wasm.state())),
    admissionBuffer: () => Number(wasm.admission_buffer()),
    admitPlaybackJson: length => Number(wasm.admit_playback_json(length)),
    writeMemory,
  }
}

export interface IntentDispatch {
  result: IntentOutcome
  sequence: number
}

/**
 * Browser-side sequence allocator for the intent core.  Bind starts a new
 * binding at sequence 0; every dispatched request/observation increments the
 * per-binding sequence first, including refused dispatches.
 */
export class PlaybackIntentBridge {
  private bound = false
  private generation: number | null = null
  private nextSequence = 1

  constructor(private readonly core: MediaIntentCore) {}

  reset(): void {
    this.core.reset()
    this.bound = false
    this.generation = null
    this.nextSequence = 1
  }

  isBound(): boolean {
    return this.bound
  }

  bindingGeneration(): number | null {
    return this.generation
  }

  state(): IntentState {
    return normalizeIntentState(this.core.state())
  }

  bind(generation: number): IntentDispatch {
    if (!Number.isSafeInteger(generation) || generation <= 0) {
      return { result: INTENT_OUTCOME.REFUSED, sequence: 0 }
    }
    const result = normalizeIntentOutcome(this.core.dispatch(INTENT_OP.BIND, generation, 0))
    if (result === INTENT_OUTCOME.BINDING_CHANGE) {
      this.bound = true
      this.generation = generation
      this.nextSequence = 1
    }
    return { result, sequence: 0 }
  }

  unbind(): IntentDispatch {
    if (!this.bound || this.generation === null) {
      return { result: INTENT_OUTCOME.REFUSED, sequence: 0 }
    }
    const sequence = this.nextSequence++
    const generation = this.generation
    const result = normalizeIntentOutcome(
      this.core.dispatch(INTENT_OP.UNBIND, generation, sequence),
    )
    if (result === INTENT_OUTCOME.BINDING_CHANGE) {
      this.bound = false
      this.generation = null
    }
    return { result, sequence }
  }

  request(op: IntentRequestOp): IntentDispatch {
    if (!this.bound || this.generation === null) {
      return { result: INTENT_OUTCOME.REFUSED, sequence: 0 }
    }
    const sequence = this.nextSequence++
    const result = normalizeIntentOutcome(this.core.dispatch(op, this.generation, sequence))
    return { result, sequence }
  }

  observe(op: IntentObservationOp): IntentDispatch {
    if (!this.bound || this.generation === null) {
      return { result: INTENT_OUTCOME.REFUSED, sequence: 0 }
    }
    const sequence = this.nextSequence++
    const result = normalizeIntentOutcome(this.core.dispatch(op, this.generation, sequence))
    return { result, sequence }
  }
}
