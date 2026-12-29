import { Tokenizer } from '@huggingface/tokenizers'
import { unzipSync } from 'fflate'
import * as ort from 'onnxruntime-web/wasm'
import { compactPack } from './modelCatalog'

// Verify the entire archive before decompression, parsing or model execution.
let tokenizer: Tokenizer
let labels: Record<string, string>
let session: ort.InferenceSession

async function load(file: Blob) {
  if (file.size !== compactPack.bytes) throw Error('Unexpected pack size')
  const bytes = await file.arrayBuffer()
  const hash = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes))
  if (Array.from(hash, b => b.toString(16).padStart(2, '0')).join('') !== compactPack.sha256) throw Error('Incorrect pack')
  const archive = unzipSync(new Uint8Array(bytes))
  const read = (key: string) => JSON.parse(new TextDecoder().decode(archive[key]))
  tokenizer = new Tokenizer(read('tokenizer.json'), {})
  labels = read('labels.json')
  const base = new URL(`${import.meta.env.BASE_URL}vendor/onnxruntime-web/`, self.location.origin)
  ort.env.wasm.wasmPaths = {
    mjs: new URL('ort-wasm-simd-threaded.mjs', base).href,
    wasm: new URL('ort-wasm-simd-threaded.wasm', base).href,
  }
  ort.env.wasm.numThreads = 1
  session = await ort.InferenceSession.create(archive['compact.onnx'], { executionProviders: ['wasm'] })
}

async function classify(text: string, device: string) {
  const normalized = text.toLowerCase() + (/[.!?]$/.test(text) ? '' : '.')
  const parts = ['(', '[P]', `operation for ${device}`, '(',
    ...Object.values(labels).flatMap(label => ['[L]', label]), ')', ')', '[SEP_TEXT]',
    ...(normalized.match(/[\p{L}\p{N}_]+(?:-[\p{L}\p{N}_]+)*|\S/gu) ?? [])]
  const ids: number[] = [], pos: number[] = []
  for (const part of parts) {
    if (part === '[L]') pos.push(ids.length)
    ids.push(...tokenizer.encode(part, { add_special_tokens: false }).ids)
    if (ids.length > 128) return 'none'
  }
  const tensor = (values: number[], dims: number[]) => new ort.Tensor('int64', BigInt64Array.from(values, BigInt), dims)
  const { logits } = await session.run({ ids: tensor(ids, [1, ids.length]), positions: tensor(pos, [pos.length]) })
  const scores = logits.data
  if (!(scores instanceof Float32Array) || scores.length !== pos.length || !scores.every(Number.isFinite)) throw Error('Invalid scores')
  const best = Math.max(...scores)
  return scores.lastIndexOf(best) === scores.indexOf(best) ? Object.keys(labels)[scores.indexOf(best)] : 'none'
}

let queue = Promise.resolve()
self.onmessage = ({ data }) => {
  queue = queue.then(async () => {
    if (data.file) await load(data.file)
    const label = data.file ? 'ready' : await classify(data.text, data.device)
    self.postMessage({ id: data.id, label })
  }).catch(() => self.postMessage({ id: data.id, label: 'error' }))
}
