import { build } from 'esbuild'
import { mkdtemp, readdir, rm } from 'node:fs/promises'
import { spawnSync } from 'node:child_process'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const testsDir = join(root, 'tests')
const outDir = await mkdtemp(join(root, '.test-build-'))

try {
  const entries = (await readdir(testsDir))
    .filter(name => name.endsWith('.test.ts'))
    .map(name => join(testsDir, name))
  if (entries.length === 0) throw new Error('No TypeScript tests found in controller/ui/tests')
  await build({
    entryPoints: entries,
    outdir: outDir,
    bundle: true,
    format: 'esm',
    platform: 'node',
    target: 'node20',
    sourcemap: 'inline',
    logLevel: 'warning',
  })
  const compiled = (await readdir(outDir))
    .filter(name => name.endsWith('.js'))
    .map(name => join(outDir, name))
  const result = spawnSync(process.execPath, ['--test', ...compiled], {
    cwd: root,
    stdio: 'inherit',
  })
  process.exitCode = result.status ?? 1
} finally {
  await rm(outDir, { recursive: true, force: true })
}
