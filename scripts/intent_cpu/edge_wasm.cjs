// Same WASM backend as Setup, replaying already tokenized classification requests.
const fs = require('node:fs')
const ui = require('node:path').resolve('../../controller/ui')
const ort = require('node:module').createRequire(`${ui}/package.json`)('onnxruntime-web/wasm')
const root = process.argv[2]
const variant = process.argv[3]
const tensor = (values, dims) => new ort.Tensor('int64',BigInt64Array.from(values, BigInt),dims)
const best = v => v.indexOf(Math.max(...v))
async function run() {
  ort.env.wasm.numThreads = 1
  const t = performance.now()
  const session = await ort.InferenceSession.create(new Uint8Array(fs.readFileSync(`${root}/${variant}.onnx`)),{executionProviders:['wasm']})
  const load_ms = Math.round(performance.now()-t)
  const times = []
  let changes = 0
  for (const [ids,pos,ref] of JSON.parse(fs.readFileSync(`${root}/${variant}.feeds.json`))) {
    const start = performance.now()
    const {logits} = await session.run({ids:tensor(ids,[1,ids.length]),positions:tensor(pos,[pos.length])})
    times.push(performance.now()-start)
    if (!logits.data.every(Number.isFinite)) throw Error('invalid WASM logits')
    if (best(logits.data)!==best(ref)) changes++
  }
  const warm = times.slice(1).sort((a,b)=>a-b)
  console.log(JSON.stringify({load_ms,changes,requests:times.length,warm_median_ms:warm[Math.floor(warm.length/2)],peak_mib:Math.round(process.resourceUsage().maxRSS/1024)}))
}
run()
