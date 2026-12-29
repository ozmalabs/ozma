import { useEffect, useRef, useState } from 'react'
import { apiFetch } from '../api/client'
import type { Endpoint } from './contextGraph'
import type { EndpointHint } from './endpointMemory'
import type { TaskClassification } from './taskClassifier'

function count(value: unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0
}

type WindowData = { successes: number; failures: number; median_ms: number | null }
function validWindow(value: WindowData) {
  return value && count(value.successes) && count(value.failures) && (value.median_ms === null ||
    (value.successes >= 3 && Number.isFinite(value.median_ms) && value.median_ms >= 0))
}

type Usage = { latest_age_s: number; latest_pct: number; samples: number; median_pct: number | null; previous_pct: number | null; warning_pct: number; elevated: boolean }
const percent = (n: unknown): n is number => typeof n === 'number' && Number.isFinite(n) && n >= 0 && n <= 100

function describe(data: { node_id: string; last_seen_age_s: number | null; node_usage?: Record<string, Usage>; tcp_connect: {
  latest_age_s: number; current: WindowData; previous: WindowData
} | null }, id: string) {
  if (data?.node_id !== id) throw Error('Unexpected node')
  const age = data.last_seen_age_s
  const lines = [count(age) ? `Controller last saw this node ${age}s ago (${age < 60 ? 'online by the 60s rule' : 'no recent contact'}).` : 'Last contact unknown.']
  const high: string[] = []
  const missing: string[] = []
  for (const [key, label] of [['cpu_usage', 'CPU'], ['ram_usage', 'Memory'], ['gpu_usage', 'GPU']]) {
    const sample = data.node_usage?.[key]
    if (!sample || !count(sample.latest_age_s) || sample.latest_age_s > 20 || !percent(sample.latest_pct) || !count(sample.samples) || !sample.samples) {
      missing.push(label)
      continue
    }
    let line = `Node ${label}: ${sample.latest_pct}% (${sample.latest_age_s}s ago).`
    if (sample.samples >= 3 && percent(sample.median_pct)) {
      line += ` Last-minute median ${sample.median_pct}% across ${sample.samples} samples.`
      if (percent(sample.previous_pct)) line += ` Previous minute ${sample.previous_pct}%.`
      if (sample.elevated === true && percent(sample.warning_pct) && sample.median_pct >= sample.warning_pct) high.push(`${label} (≥${sample.warning_pct}%)`)
    } else line += ' Too few samples to assess sustained usage.'
    lines.push(line)
  }
  if (missing.length) lines.push(`No recent node data: ${missing.join(', ')}.`)
  if (high.length) lines.push(`Elevated median usage: ${high.join(', ')}. Check workloads on the node. This does not establish the cause of the slowdown.`)
  lines.push('Usage describes the reporting node, which may be separate from the connected computer.')
  const tcp = data.tcp_connect
  if (!tcp || !count(tcp.latest_age_s) || tcp.latest_age_s > 20 || !validWindow(tcp.current) || !validWindow(tcp.previous)) {
    return [...lines, 'No fresh connection measurements.']
  }
  const { current, previous } = tcp
  lines.push(`Controller TCP checks over the last minute: ${current.successes} succeeded, ${current.failures} failed. Latest check ${tcp.latest_age_s}s ago.`)
  if (current.failures) lines.push('Some connection checks failed. Check the node service and network path.')
  if (current.median_ms !== null) {
    lines.push(`Median connection time: ${current.median_ms} ms.`)
    if (previous.median_ms !== null) {
      const diff = current.median_ms - previous.median_ms
      lines.push(`Previous minute: ${previous.median_ms} ms (${previous.successes} successes, ${previous.failures} failures). Change: ${diff > 0 ? '+' : ''}${diff.toFixed(2)} ms.`)
    }
  }
  if (current.median_ms === null || previous.median_ms === null) lines.push('Comparison requires three successes in each minute.')
  lines.push('Connection time alone cannot establish the cause of slow performance.')
  return lines
}

export default function StatusCheck({ task, devices, hints }: { task: TaskClassification; devices: Endpoint[]; hints: EndpointHint[] }) {
  const [selected, setSelected] = useState('')
  const [lines, setLines] = useState<string[]>([])
  const [busy, setBusy] = useState(false)
  const pending = useRef<AbortController | null>(null)
  const expiry = useRef<number | undefined>(undefined)
  useEffect(() => () => { pending.current?.abort(); pending.current = null; window.clearTimeout(expiry.current) }, [])
  const first = task.parts[0]
  if (!first || task.truncated || task.structure === 'Alternative' || !(first.kind === 'status' || first.kind === 'diagnosis'
    || (first.kind === 'planning' && /\b(latency|connection time|CPU|GPU|RAM|memory)\b/i.test(first.text)))) return null
  const nodes = devices.filter(d => d.type === 'node' && d.id.startsWith('node:') && d.id.length > 5 && d.name && devices.filter(o => o.id === d.id).length === 1)
  if (!nodes.length) return null
  const matches = nodes.filter(d => [d.name, ...hints.filter(h => h.deviceId === d.id && h.name === d.name).map(h => h.alias)].some(name =>
    name && new RegExp(`(?<![\\p{L}\\p{N}_])${name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}(?![\\p{L}\\p{N}_])`, 'iu').test(first.text)))
  const node = selected ? nodes.find(d => d.id === selected) : matches.length === 1 ? matches[0] : undefined
  async function check() {
    if (!node || busy) return
    const id = node.id.slice(5)
    const controller = new AbortController()
    pending.current = controller
    window.clearTimeout(expiry.current)
    const timeout = window.setTimeout(() => controller.abort(), 8000)
    setLines([])
    setBusy(true)
    try {
      const res = await apiFetch(`/api/v1/intent/status?${new URLSearchParams({ node_id: id })}`, { signal: controller.signal, cache: 'no-store' })
      if (!res.ok) throw Error('Unavailable')
      const result = describe(await res.json(), id)
      if (pending.current !== controller) return
      setLines(result)
      expiry.current = window.setTimeout(() => setLines(['Snapshot expired. Check again for current observations.']), 30000)
    } catch {
      if (pending.current === controller) setLines(['Status unavailable. Sign in with permission to use this computer.'])
    } finally {
      window.clearTimeout(timeout)
      if (pending.current === controller) { pending.current = null; setBusy(false) }
    }
  }
  return <div className="space-y-2 rounded-lg bg-oz-bg p-3">
    <p>Read recent controller observations for one computer. Only its ID is sent. This does not run the plan.</p>
    <select aria-label="Computer to check" className="bg-oz-bg p-1" disabled={busy} value={node?.id ?? ''}
      onChange={e => { window.clearTimeout(expiry.current); setLines([]); setSelected(e.target.value) }}>
      <option value="" disabled>Choose a computer</option>
      {nodes.map(d => <option key={d.id} value={d.id}>{d.name} ({d.id})</option>)}
    </select>
    <button type="button" className="text-oz-primary" disabled={!node || busy} onClick={check}>{busy ? 'Checking…' : 'Check node status'}</button>
    {lines.map(line => <p key={line}>{line}</p>)}
    {task.parts.some(p => /\b(yesterday|last week|last month)\b/i.test(p.text)) && <p>This check covers only the last two minutes. Older history is unavailable here.</p>}
  </div>
}
