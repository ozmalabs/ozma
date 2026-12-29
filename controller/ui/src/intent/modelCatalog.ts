import pack from './compactPack.json'

export const compactPack = { ...pack, url: `${import.meta.env.BASE_URL}${pack.path}` }

export function canProbeCompact() {
  const memory = (navigator as Navigator & { deviceMemory?: number }).deviceMemory
  return memory !== undefined && memory >= 4 && navigator.hardwareConcurrency >= 4
}

// This cache is dedicated to model data. It is never used as an HTTP response cache.
const store = 'ozma-intent-packs-v1'
const key = `${compactPack.url}?sha256=${compactPack.sha256}`

export async function savedPack(): Promise<Blob | null> {
  const response = await caches.match(key, { cacheName: store })
  return response ? response.blob() : null
}

export async function savePack(bytes: Blob) {
  const cache = await caches.open(store)
  await cache.put(key, new Response(bytes))
}

export async function removePack() {
  await caches.delete(store)
}

export async function downloadPack(signal: AbortSignal) {
  const response = await fetch(compactPack.url, { signal, mode: 'same-origin', redirect: 'error', cache: 'no-store' })
  if (!response.ok || !response.body) throw Error('Controller does not provide this pack')
  const reader = response.body.getReader()
  const chunks: BlobPart[] = []
  let size = 0
  while (true) {
    const { value, done } = await reader.read()
    if (done) break
    size += value.byteLength
    if (size > compactPack.bytes) {
      await reader.cancel()
      throw Error('Oversize archive')
    }
    chunks.push(value)
  }
  return new Blob(chunks)
}
