// Check the JS tokenizer and WASM path starting from unprocessed user text.
import fs from 'node:fs'
import path from 'node:path'
import { createRequire } from 'node:module'
import { pathToFileURL } from 'node:url'

const root = process.env.INTENT_EDGE || '/tmp/opencode/intent-edge'
const variant = process.argv[2] || 'embed'
const local = createRequire(path.resolve('package.json'))
const module = await import(pathToFileURL(local.resolve('@huggingface/tokenizers')))
const { Tokenizer } = module.default || module
const ort = createRequire(path.resolve('../../controller/ui/package.json'))('onnxruntime-web/wasm')
const read = name => JSON.parse(fs.readFileSync(`${root}/${name}.json`))
const labels = read('labels')
const tokenizer = new Tokenizer(read('tokenizer'), {})
const tensor = (values, dims) => new ort.Tensor('int64', BigInt64Array.from(values, BigInt), dims)
ort.env.wasm.numThreads = 1
const session = await ort.InferenceSession.create(new Uint8Array(fs.readFileSync(`${root}/${variant}.onnx`)), {executionProviders: ['wasm']})
const refs = read('reference')
const feeds = read(`${variant}.feeds`)
const timings = []
for (const [i, [text, device, expected]] of refs.entries()) {
  const start = performance.now()
  const normalized = text.toLowerCase() + (/[.!?]$/.test(text) ? '' : '.')
  const parts = ['(', '[P]', `operation for ${device}`, '(',
    ...Object.values(labels).flatMap(label => ['[L]', label]), ')', ')', '[SEP_TEXT]',
    ...normalized.match(/[\p{L}\p{N}_]+(?:-[\p{L}\p{N}_]+)*|\S/gu)]
  const ids = [], pos = []
  for (const part of parts) {
    if (part === '[L]') pos.push(ids.length)
    ids.push(...tokenizer.encode(part, {add_special_tokens: false}).ids)
  }
  if (ids.join() !== feeds[i][0].join() || pos.join() !== feeds[i][1].join()) throw Error(`Tokenizer: ${text}`)
  const {logits} = await session.run({ids: tensor(ids,[1,ids.length]),positions: tensor(pos,[pos.length])})
  const best = logits.data.indexOf(Math.max(...logits.data))
  if (Object.keys(labels)[best] !== expected) throw Error(`Prediction: ${text}`)
  timings.push(performance.now()-start)
}
console.log({variant, matched: timings.length, median_ms: timings.sort((a,b)=>a-b)[Math.floor(timings.length/2)]})
