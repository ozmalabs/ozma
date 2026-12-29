// Optional post-build step. Never download or include model weights by default.
import { createHash, randomUUID } from 'node:crypto'
import { access, readFile, rename, rm, writeFile } from 'node:fs/promises'
import { join } from 'node:path'

const [archive, output = '../static/ui'] = process.argv.slice(2)
if (!archive) throw Error('Usage: npm run stage:compact -- /path/to/pack.zip [UI build directory]')
await access(join(output, 'index.html'))
const compactPack = JSON.parse(await readFile('src/intent/compactPack.json', 'utf8'))
const bytes = await readFile(archive)
if (bytes.length !== compactPack.bytes || createHash('sha256').update(bytes).digest('hex') !== compactPack.sha256) {
  throw Error('Archive does not match the compact model catalogue')
}
const target = join(output, compactPack.path)
const temp = `${target}.${randomUUID()}.tmp`
try {
  await writeFile(temp, bytes, { flag: 'wx' })
  await rename(temp, target)
} finally {
  await rm(temp, { force: true })
}
console.log(`Staged ${compactPack.id}: ${target}`)
