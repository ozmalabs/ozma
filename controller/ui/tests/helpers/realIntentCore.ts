import { existsSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import {
  loadMediaIntentCore,
  type IntentOutcome,
  type MediaIntentCore,
} from '../../src/media/intentCore'

export interface RecordedDispatch {
  op: number
  generation: number
  sequence: number
  result: IntentOutcome
  stateAfter: number
}

export interface RecordedRealIntentCore {
  core: MediaIntentCore
  dispatched: RecordedDispatch[]
  state(): number
}

export async function loadRecordedRealIntentCore(): Promise<RecordedRealIntentCore | null> {
  const wasmPath = resolve(process.cwd(), 'public/media-intent.wasm')
  if (!existsSync(wasmPath)) return null
  const bytes = readFileSync(wasmPath)
  let real: MediaIntentCore
  try {
    real = await loadMediaIntentCore({
      url: '/ui/media-intent.wasm',
      fetchImpl: async () => new Response(bytes, { status: 200 }),
    })
  } catch (error) {
    // The admission exports are added by the shared Rust core.  Until that
    // artifact is rebuilt, skip real-core tests instead of masking the failure.
    if (
      error instanceof Error
      && error.message.includes('admission_buffer')
      && error.message.includes('admit_playback_json')
    ) return null
    throw error
  }
  const dispatched: RecordedDispatch[] = []
  const core: MediaIntentCore = {
    reset: () => real.reset(),
    state: () => real.state(),
    dispatch: (op, generation, sequence) => {
      const result = real.dispatch(op, generation, sequence)
      dispatched.push({
        op,
        generation,
        sequence,
        result,
        stateAfter: real.state(),
      })
      return result
    },
    admissionBuffer: () => real.admissionBuffer!(),
    admitPlaybackJson: length => real.admitPlaybackJson!(length),
    writeMemory: (offset, bytes) => real.writeMemory!(offset, bytes),
  }
  return {
    core,
    dispatched,
    state: () => real.state(),
  }
}
