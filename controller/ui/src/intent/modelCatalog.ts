import pack from './compactPack.json'

export const compactPack = {
  ...pack, url: `${import.meta.env.BASE_URL}${pack.path}`, cache: 'ozma-intent-packs-v1',
  trial: { memoryGiB: 4, threads: 4, iterations: 3, maxMs: 200 },
}
