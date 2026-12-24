import { spawnSync } from 'node:child_process'
import { access, stat } from 'node:fs/promises'
import { constants } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const sourceDir = resolve(root, '../../ozma-media-intent')
const builder = join(sourceDir, 'build-web.sh')
const output = join(root, 'public/media-intent.wasm')

async function exists(path) {
  try {
    await access(path, constants.F_OK)
    return true
  } catch {
    return false
  }
}

if (!(await exists(builder))) {
  if (await exists(output)) {
    console.log('media-intent wasm: using existing public/media-intent.wasm')
  } else {
    console.warn(
      'media-intent wasm: ../../ozma-media-intent/build-web.sh is unavailable; '
      + 'the UI will use the local mock intent core until the WASM artifact is built.',
    )
  }
  process.exit(0)
}

const result = spawnSync('bash', [builder, output], {
  cwd: sourceDir,
  stdio: 'inherit',
  env: { ...process.env, OZMA_MEDIA_INTENT_OUT: output },
})
if (result.error) {
  console.error(`media-intent wasm: could not run build-web.sh: ${result.error.message}`)
  process.exit(1)
}
if (result.status !== 0) {
  console.error(`media-intent wasm: build-web.sh exited with status ${result.status ?? 'unknown'}`)
  process.exit(result.status ?? 1)
}
const info = await stat(output).catch(() => null)
if (!info || !info.isFile() || info.size === 0) {
  console.error('media-intent wasm: build-web.sh did not produce public/media-intent.wasm')
  process.exit(1)
}
console.log(`media-intent wasm: ready at public/media-intent.wasm (${info.size} bytes)`)
