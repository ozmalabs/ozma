import * as ort from 'onnxruntime-web/wasm'

type Device = { id: string; name?: string }
type Intent = { name: string; description?: string }
export type SemanticPreview = {
  source: 'local-model' | 'local-rule-based'
  intentName: string | null
  summary: string
  signals: string[]
  matchedTarget: Device | null
}

const APP_BASE = import.meta.env.BASE_URL
const MODEL_BASE = `${APP_BASE}models/intent/all-MiniLM-L6-v2/`
const MAX_TOKENS = 64
const ACCEPT_SIMILARITY = 0.48
const ACCEPT_MARGIN = 0.055
const BUILTIN_EXAMPLES: Record<string, string[]> = {
  control: ['control another computer with keyboard and mouse', 'interact with a remote machine'],
  preview: ['show a thumbnail or low quality preview', 'quickly glance at a remote screen'],
  observe: ['watch a computer without controlling it', 'view or monitor a remote machine read only'],
  desktop: ['use a full remote desktop with video and keyboard mouse input', 'work interactively on another computer'],
}

let sessionPromise: Promise<ort.InferenceSession> | null = null
let vocabPromise: Promise<Map<string, number>> | null = null
let inferenceQueue: Promise<void> = Promise.resolve()
let candidateCache = new Map<string, Promise<Array<{ name: string; vector: Float32Array }>>>()

function localAsset(name: string): string {
  return `${MODEL_BASE}${name}`
}

function getSession(): Promise<ort.InferenceSession> {
  if (!sessionPromise) {
    // Model and WASM binaries are shipped with this UI. Never use an external model/CDN.
    ort.env.wasm.wasmPaths = {
      mjs: `${APP_BASE}vendor/onnxruntime-web/ort-wasm-simd-threaded.mjs`,
      wasm: `${APP_BASE}vendor/onnxruntime-web/ort-wasm-simd-threaded.wasm`,
    }
    ort.env.wasm.numThreads = 1
    sessionPromise = ort.InferenceSession.create(localAsset('onnx/model_int8.onnx'), {
      executionProviders: ['wasm'],
      graphOptimizationLevel: 'all',
    }).catch(error => {
      sessionPromise = null
      throw error
    })
  }
  return sessionPromise
}

async function getVocab(): Promise<Map<string, number>> {
  if (!vocabPromise) {
    vocabPromise = fetch(localAsset('vocab.txt'), { credentials: 'same-origin' })
      .then(response => {
        if (!response.ok) throw new Error('Local intent tokenizer is unavailable')
        return response.text()
      })
      .then(text => new Map(text.split(/\r?\n/).map((token, index) => [token, index])))
      .catch(error => {
        vocabPromise = null
        throw error
      })
  }
  return vocabPromise
}

function isPunctuation(char: string): boolean {
  return /[!-/:-@[-`{-~]/.test(char) || /\p{P}/u.test(char)
}

function basicTokens(text: string): string[] {
  const clean = text.replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\ufffd]/g, ' ').normalize('NFD')
    .replace(/[\u0300-\u036f]/g, '').toLowerCase()
  const tokens: string[] = []
  let current = ''
  for (const char of clean) {
    if (/\s/u.test(char)) {
      if (current) tokens.push(current)
      current = ''
    } else if (isPunctuation(char)) {
      if (current) tokens.push(current)
      current = ''
      tokens.push(char)
    } else {
      current += char
    }
  }
  if (current) tokens.push(current)
  return tokens
}

function wordPieces(token: string, vocab: Map<string, number>): number[] {
  if (token.length > 100) return [vocab.get('[UNK]') ?? 100]
  const pieces: number[] = []
  let start = 0
  while (start < token.length) {
    let end = token.length
    let found: number | undefined
    while (start < end) {
      const piece = `${start ? '##' : ''}${token.slice(start, end)}`
      found = vocab.get(piece)
      if (found !== undefined) break
      end -= 1
    }
    if (found === undefined) return [vocab.get('[UNK]') ?? 100]
    pieces.push(found)
    start = end
  }
  return pieces
}

function encode(text: string, vocab: Map<string, number>): number[] {
  const ids = [vocab.get('[CLS]') ?? 101]
  for (const token of basicTokens(text)) {
    ids.push(...wordPieces(token, vocab))
    if (ids.length >= MAX_TOKENS - 1) break
  }
  ids.push(vocab.get('[SEP]') ?? 102)
  return ids.slice(0, MAX_TOKENS)
}

function unit(vector: Float32Array): Float32Array {
  let magnitude = 0
  for (const item of vector) magnitude += item * item
  magnitude = Math.sqrt(magnitude) || 1
  return Float32Array.from(vector, item => item / magnitude)
}

async function embed(text: string): Promise<Float32Array> {
  const [vocab, session] = await Promise.all([getVocab(), getSession()])
  const ids = encode(text, vocab)
  const inputIds = BigInt64Array.from(ids, value => BigInt(value))
  const attentionMask = BigInt64Array.from(ids, () => 1n)
  const feeds: Record<string, ort.Tensor> = {
    input_ids: new ort.Tensor('int64', inputIds, [1, ids.length]),
    attention_mask: new ort.Tensor('int64', attentionMask, [1, ids.length]),
  }
  if (session.inputNames.includes('token_type_ids')) {
    feeds.token_type_ids = new ort.Tensor('int64', BigInt64Array.from(ids, () => 0n), [1, ids.length])
  }
  // The single-threaded WASM backend does not safely run many concurrent
  // InferenceSession.run calls. Candidate initialization and typing can both
  // request embeddings at once, so serialize runs through the shared session.
  const run = inferenceQueue.then(() => session.run(feeds))
  inferenceQueue = run.then(() => undefined, () => undefined)
  const output = await run
  const hidden = output[session.outputNames[0]]
  if (!(hidden.data instanceof Float32Array) || hidden.dims.length !== 3) throw new Error('Unexpected local model output')
  const width = hidden.dims[2]
  const vector = new Float32Array(width)
  for (let i = 0; i < ids.length; i += 1) {
    for (let j = 0; j < width; j += 1) vector[j] += hidden.data[i * width + j]
  }
  for (let j = 0; j < width; j += 1) vector[j] /= ids.length
  return unit(vector)
}

function dot(left: Float32Array, right: Float32Array): number {
  let score = 0
  for (let i = 0; i < left.length; i += 1) score += left[i] * right[i]
  return score
}

// Share the bundled session and queue with routing. Cache only fixed examples.
const examples = new Map<string, Promise<Float32Array>>()
export async function rankTasks(text: string, labels: Record<string, string[]>) {
  const query = await embed(text)
  const ranked = await Promise.all(Object.entries(labels).map(async ([label, phrases]) => {
    const scores = await Promise.all(phrases.map(async phrase => {
      let vector = examples.get(phrase)
      if (!vector) {
        vector = embed(phrase)
        examples.set(phrase, vector)
        vector.catch(() => examples.delete(phrase))
      }
      return dot(query, await vector)
    }))
    return { label, score: Math.max(...scores) }
  }))
  return ranked.sort((a, b) => b.score - a.score)
}

function exactDevice(text: string, devices: Device[]): { device: Device | null; ambiguous: boolean } {
  const normalized = text.normalize('NFKC').toLocaleLowerCase().trim()
  const matches = devices.filter(device => {
    const name = device.name?.normalize('NFKC').toLocaleLowerCase().trim()
    if (!name || name.length < 2) return false
    // A complete name must occur as a phrase with non-word boundaries. No fuzzy names/IDs.
    const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
    return new RegExp(`(^|[^\\p{L}\\p{N}_])${escaped}($|[^\\p{L}\\p{N}_])`, 'u').test(normalized)
  })
  return { device: matches.length === 1 ? matches[0] : null, ambiguous: matches.length > 1 }
}

function candidateTexts(name: string, intent: Intent): string[] {
  const examples = BUILTIN_EXAMPLES[name] ?? []
  return [intent.description ? `${name}: ${intent.description}` : name, ...examples]
}

async function candidates(intents: Record<string, Intent>): Promise<Array<{ name: string; vector: Float32Array }>> {
  const available = Object.entries(intents)
    .filter(([name, intent]) => BUILTIN_EXAMPLES[name] && intent?.name === name)
    .sort(([a], [b]) => a.localeCompare(b))
  const key = available.map(([name, intent]) => `${name}:${intent.description ?? ''}`).join('|')
  let promise = candidateCache.get(key)
  if (!promise) {
    promise = Promise.all(available.map(async ([name, intent]) => {
      const vectors = await Promise.all(candidateTexts(name, intent).map(embed))
      const average = new Float32Array(vectors[0]?.length ?? 0)
      for (const vector of vectors) for (let i = 0; i < vector.length; i += 1) average[i] += vector[i] / vectors.length
      return { name, vector: unit(average) }
    }))
    candidateCache.set(key, promise)
    promise.catch(() => candidateCache.delete(key))
  }
  return promise
}

function matchSummary(name: string): string {
  const labels: Record<string, string> = {
    control: 'This sounds like a request to control a computer.',
    preview: 'This sounds like a request for a quick preview.',
    observe: 'This sounds like a request to watch without controlling.',
    desktop: 'This sounds like a request for an interactive remote desktop.',
  }
  return labels[name] ?? `This sounds closest to the built-in “${name}” routing intent.`
}

export async function semanticIntentPreview(
  text: string,
  availableIntents: Record<string, Intent>,
  devices: Device[],
): Promise<SemanticPreview> {
  const [query, intentCandidates] = await Promise.all([embed(text), candidates(availableIntents)])
  const ranked = intentCandidates.map(candidate => ({ ...candidate, score: dot(query, candidate.vector) }))
    .sort((a, b) => b.score - a.score)
  const best = ranked[0]
  const margin = best ? best.score - (ranked[1]?.score ?? -1) : 0
  const accepted = best && best.score >= ACCEPT_SIMILARITY && margin >= ACCEPT_MARGIN
  const target = exactDevice(text, devices)
  const name = accepted ? best.name : null
  const signals = accepted
    ? [`Local MiniLM cosine similarity ${best.score.toFixed(2)}; margin ${margin.toFixed(2)}.`]
    : best
      ? [`Uncertain: best local similarity ${best.score.toFixed(2)}, margin ${margin.toFixed(2)}.`]
      : []
  return {
    source: 'local-model',
    intentName: name,
    summary: name ? matchSummary(name) : 'I am not confident enough to map that wording to a built-in routing intent.',
    signals: target.ambiguous ? [...signals, 'More than one exact device name appears; no device is suggested.'] : signals,
    matchedTarget: target.device,
  }
}
