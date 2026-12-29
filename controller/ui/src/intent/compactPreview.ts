import type { SemanticPreview } from './localSemanticPreview'

type Device = { id: string; name?: string; type?: string }
type Catalog = Record<string, { name: string; streams?: Array<{ media_type: string }> }>

export class CompactPreview {
  private worker = new Worker(new URL('./compact.worker.ts', import.meta.url), { type: 'module' })
  private next = 0
  private pending = new Map<number, (label: string) => void>()
  private closed = false

  constructor() {
    this.worker.onmessage = ({ data }) => this.pending.get(data.id)?.(data.label)
    this.worker.onerror = () => this.close()
  }

  close() {
    this.closed = true
    this.worker.terminate()
    for (const finish of this.pending.values()) finish('error')
  }

  private request(input: object) {
    return new Promise<string>((resolve, reject) => {
      if (this.closed) return reject(Error('Worker stopped'))
      const id = ++this.next
      const timer = window.setTimeout(() => this.close(), 30000)
      this.pending.set(id, label => {
        clearTimeout(timer)
        this.pending.delete(id)
        if (label === 'error') reject(Error('Local inference failed'))
        else resolve(label)
      })
      this.worker.postMessage({ ...input, id })
    })
  }

  async load(file: Blob) {
    if (await this.request({ file }) !== 'ready') throw Error('Unsupported pack')
  }

  async benchmark() {
    const probe = { text: 'Send keyboard to Atlas', device: 'Atlas' }
    await this.request(probe)
    const start = performance.now()
    for (let i = 0; i < 3; i++) await this.request(probe)
    return Math.round((performance.now() - start) / 3)
  }

  async preview(text: string, intents: Catalog, devices: Device[]): Promise<SemanticPreview> {
    const unclear: SemanticPreview = {
      source: 'local-model', intentName: null, matchedTarget: null, signals: ['GLiNER compact'],
      summary: 'I need one supported operation and one unambiguous computer name. No route is suggested.',
    }
    const matches = devices.filter(({ name }) => {
      const escaped = name?.trim().replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
      return escaped && escaped.length >= 2 && new RegExp(`(^|[^\\p{L}\\p{N}_])${escaped}($|[^\\p{L}\\p{N}_])`, 'iu').test(text)
    })
    const target = matches[0]
    if (matches.length !== 1 || !target.name || target.type !== 'node') return unclear
    // This browser adapter only supports single operations. Do not approximate a compound request.
    const wording = text.toLowerCase().replaceAll('’', "'")
    if (/\b(and|or|while|then|but|except|instead|never|no|not|without|mute|silently|preserve|keep|leave)\b|n't\b|[,;\n]/.test(wording)) return unclear
    const label = await this.request({ text, device: target.name })
    const intent = intents[label]
    if (!['control','preview','observe','desktop'].includes(label) || intent?.name !== label) return unclear
    // Positive input intent must be explicit outside the device name.
    const action = wording.replace(target.name.trim().toLowerCase(), '@target').trim().replace(/[.!?]$/, '')
    if (label === 'control' || label === 'desktop' || intent.streams?.some(s => s.media_type === 'hid')) {
      const control = /^(?:please )?(?:control|(?:send|use|move) (?:my |the )?(?:keyboard|mouse) (?:to|on)) @target$/
      const desktop = /^(?:please )?(?:work interactively on|open (?:an? )?interactive (?:remote )?desktop on) @target$/
      if (!(label === 'control' && control.test(action)) && !(label === 'desktop' && desktop.test(action))) return unclear
    }
    return { ...unclear, intentName: label, matchedTarget: target, summary: `Suggested ${label} for ${target.name}.` }
  }
}
