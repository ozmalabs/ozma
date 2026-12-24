import {
  INTENT_OP,
  INTENT_OUTCOME,
  INTENT_STATE,
  type IntentState,
  type MediaIntentCore,
} from '../../src/media/intentCore'
import {
  PLAYBACK_ADMISSION_BUFFER_BYTES,
  isValidPlaybackAdmissionPayload,
  type PlaybackAdmissionPayload,
} from '../../src/media/playbackAdmission'

export interface MockAdmissionCall {
  raw: string
  payload: PlaybackAdmissionPayload | null
  byteLength: number
  result: number
}

export interface MockMediaIntentCoreOptions {
  /** Override the default schema/state admission decision. */
  admissionDecision?: (payload: unknown) => boolean
  /** Omit the raw admission exports to exercise fail-closed behavior. */
  omitAdmissionExports?: boolean
  /** Generate an invalid admission buffer offset. */
  admissionOffset?: number
  /** Return a non-1 decision result from admitPlaybackJson. */
  admissionResult?: number
}

export interface MockMediaIntentCore extends MediaIntentCore {
  admissions: MockAdmissionCall[]
  memoryOffset: number
}

/**
 * Test-only TypeScript reducer matching `ozma-media-intent`'s `Player`, plus
 * an in-memory implementation of the raw admission_window ABI exports.
 * Production code never imports this module.
 */
export function createMockMediaIntentCore(
  options: MockMediaIntentCoreOptions = {},
): MockMediaIntentCore {
  let binding: number | null = null
  let highestBinding = 0
  let sequence = 0
  let state: IntentState = INTENT_STATE.UNKNOWN
  let pendingOp: number | null = null
  const admissions: MockAdmissionCall[] = []
  const memoryOffset = 1024
  const memory = new Uint8Array(memoryOffset + PLAYBACK_ADMISSION_BUFFER_BYTES + 512)
  const decoder = new TextDecoder()

  const isTerminal = () => state === INTENT_STATE.ENDED || state === INTENT_STATE.FAILED

  const pendingMatches = (observation: number): boolean => {
    if (pendingOp === INTENT_OP.REQUEST_PLAY) return observation === INTENT_OP.OBSERVED_PLAYING
    if (pendingOp === INTENT_OP.REQUEST_PAUSE) return observation === INTENT_OP.OBSERVED_PAUSED
    if (pendingOp === INTENT_OP.REQUEST_SEEK) return observation === INTENT_OP.OBSERVED_SEEKED
    if (pendingOp === INTENT_OP.REQUEST_STOP) {
      return observation === INTENT_OP.OBSERVED_PAUSED || observation === INTENT_OP.OBSERVED_ENDED
    }
    return false
  }

  const bind = (generation: number): number => {
    if (!Number.isSafeInteger(generation) || generation <= 0 || generation <= highestBinding) {
      return INTENT_OUTCOME.REFUSED
    }
    highestBinding = generation
    binding = generation
    sequence = 0
    pendingOp = null
    state = INTENT_STATE.READY
    return INTENT_OUTCOME.BINDING_CHANGE
  }

  const unbind = (generation: number): number => {
    if (binding !== generation) return INTENT_OUTCOME.REFUSED
    binding = null
    pendingOp = null
    state = INTENT_STATE.UNKNOWN
    return INTENT_OUTCOME.BINDING_CHANGE
  }

  const request = (op: number, generation: number, requestSequence: number): number => {
    if (
      isTerminal() || binding !== generation
      || !Number.isSafeInteger(requestSequence) || requestSequence <= sequence
    ) {
      return INTENT_OUTCOME.REFUSED
    }
    sequence = requestSequence
    pendingOp = op
    return INTENT_OUTCOME.PENDING_ACTION
  }

  const observe = (op: number, generation: number, observeSequence: number): number => {
    if (
      isTerminal() || binding !== generation
      || !Number.isSafeInteger(observeSequence) || observeSequence <= sequence
    ) {
      return INTENT_OUTCOME.REFUSED
    }
    sequence = observeSequence
    let nextState: IntentState
    switch (op) {
      case INTENT_OP.OBSERVED_PLAYING:
        nextState = INTENT_STATE.PLAYING
        break
      case INTENT_OP.OBSERVED_PAUSED:
        nextState = INTENT_STATE.PAUSED
        break
      case INTENT_OP.OBSERVED_ENDED:
        nextState = INTENT_STATE.ENDED
        break
      case INTENT_OP.OBSERVED_FAILED:
        nextState = INTENT_STATE.FAILED
        break
      case INTENT_OP.OBSERVED_SEEKED:
        nextState = state === INTENT_STATE.PLAYING || state === INTENT_STATE.PAUSED
          ? state
          : INTENT_STATE.READY
        break
      default:
        return INTENT_OUTCOME.REFUSED
    }
    if (pendingOp !== null) {
      const terminalEvent = op === INTENT_OP.OBSERVED_ENDED || op === INTENT_OP.OBSERVED_FAILED
      if (pendingMatches(op) || terminalEvent) pendingOp = null
    }
    state = nextState
    return INTENT_OUTCOME.OBSERVATION
  }

  const core: MockMediaIntentCore = {
    admissions,
    memoryOffset,
    reset() {
      binding = null
      highestBinding = 0
      sequence = 0
      state = INTENT_STATE.UNKNOWN
      pendingOp = null
    },
    dispatch(op, generation, opSequence) {
      if (
        !Number.isSafeInteger(op) || !Number.isSafeInteger(generation)
        || !Number.isSafeInteger(opSequence)
      ) return INTENT_OUTCOME.REFUSED
      switch (op) {
        case INTENT_OP.BIND:
          return bind(generation)
        case INTENT_OP.UNBIND:
          return unbind(generation)
        case INTENT_OP.REQUEST_PLAY:
        case INTENT_OP.REQUEST_PAUSE:
        case INTENT_OP.REQUEST_SEEK:
        case INTENT_OP.REQUEST_STOP:
          return request(op, generation, opSequence)
        case INTENT_OP.OBSERVED_PLAYING:
        case INTENT_OP.OBSERVED_PAUSED:
        case INTENT_OP.OBSERVED_SEEKED:
        case INTENT_OP.OBSERVED_ENDED:
        case INTENT_OP.OBSERVED_FAILED:
          return observe(op, generation, opSequence)
        default:
          return INTENT_OUTCOME.REFUSED
      }
    },
    state() {
      return state
    },
  }

  if (options.omitAdmissionExports) return core

  core.admissionBuffer = () => options.admissionOffset ?? memoryOffset
  core.writeMemory = (offset, bytes) => {
    if (
      !Number.isSafeInteger(offset) || offset < 0
      || !(bytes instanceof Uint8Array)
      || bytes.byteLength > PLAYBACK_ADMISSION_BUFFER_BYTES
      || offset + bytes.byteLength > memory.byteLength
    ) return false
    memory.set(bytes, offset)
    return true
  }
  core.admitPlaybackJson = (length) => {
    if (!Number.isSafeInteger(length) || length <= 0 || length > PLAYBACK_ADMISSION_BUFFER_BYTES) {
      admissions.push({ raw: '', payload: null, byteLength: length, result: 0 })
      return 0
    }
    const end = memoryOffset + length
    if (end > memory.byteLength) {
      admissions.push({ raw: '', payload: null, byteLength: length, result: 0 })
      return 0
    }
    const raw = decoder.decode(memory.slice(memoryOffset, end))
    let parsed: unknown = null
    try {
      parsed = JSON.parse(raw)
    } catch {
      parsed = null
    }
    const candidate = parsed as PlaybackAdmissionPayload
    const defaultValid = isValidPlaybackAdmissionPayload(parsed)
      && candidate.feedback === true
      && candidate.writer_count === 1
      && candidate.stop_reachable === true
      && candidate.status_available === true
      && (candidate.state === 'ready' || candidate.state === 'playing' || candidate.state === 'paused')
      && (
        candidate.sequence !== 0
        || (candidate.state === 'ready' && candidate.operation === 'play')
      )
    const admitted = options.admissionDecision ? options.admissionDecision(parsed) : defaultValid
    const result = options.admissionResult ?? (admitted ? 1 : 0)
    admissions.push({
      raw,
      payload: isValidPlaybackAdmissionPayload(parsed) ? parsed as PlaybackAdmissionPayload : null,
      byteLength: length,
      result,
    })
    return result
  }
  return core
}
