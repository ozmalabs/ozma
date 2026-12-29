// Execute the shipped preview under Node with local file I/O instead of browser URLs.
const fs = require('node:fs')
const {createRequire} = require('node:module')
const ui = require('node:path').resolve('../../controller/ui')
const load = createRequire(`${ui}/package.json`)
const cases = JSON.parse(fs.readFileSync('cases.json'))
const intents = JSON.parse(fs.readFileSync(0, 'utf8'))
const source = fs.readFileSync(`${ui}/src/intent/localSemanticPreview.ts`, 'utf8')
  .replace(/import \* as ort .*/, '')
  .replace(/ort.env.wasm.wasmPaths = .*?\n    }/s, '')
  .replace("localAsset('onnx/model_int8.onnx')", "new Uint8Array(fs.readFileSync(localAsset('onnx/model_int8.onnx')))")
  .replace('export async', 'async')
const {code} = load('esbuild').transformSync(source, {loader:'ts',define:{'import.meta.env.BASE_URL':JSON.stringify(`${ui}/public/`)}})
const preview = Function('ort','fs','fetch',code+';return semanticIntentPreview')(load('onnxruntime-web/wasm'),fs,async path => new Response(fs.readFileSync(path)))
async function run() {
  const rows = []
  for (const [text] of cases) {
    const start = performance.now()
    const r = await preview(text,intents,['Atlas','Vega'].map(name => ({name,id:name})))
    const answers = r.matchedTarget ? {[r.matchedTarget.name]:[r.intentName || 'none',r.signals]} : {}
    rows.push({answers,ms:performance.now()-start})
  }
  console.log(JSON.stringify({rows,peak_mib:Math.round(process.resourceUsage().maxRSS/1024)}))
}
run()
