import { useEffect, useRef, useState } from 'react'
import { apiFetch } from '../api/client'
import type { GraphPreview, StreamProposal } from './graphPreview'

type Outcome = 'Path found' | 'No path' | 'Could not verify'
async function check(stream: StreamProposal, signal: AbortSignal): Promise<Outcome> {
  const params = { source: stream.source.id, destination: stream.destination.id, intent: stream.intent }
  try {
    const response = await apiFetch(`/api/v1/routing/feasibility?${new URLSearchParams(params)}`, { signal, cache: 'no-store' })
    if (response.ok) {
      const data = await response.json()
      if (Object.entries(params).every(([key, value]) => data[key] === value)) {
        const found = data.feasible?.[stream.medium]
        if (typeof found === 'boolean') return found ? 'Path found' : 'No path'
      }
    }
  } catch { /* A failed check must never imply a usable route. */ }
  return 'Could not verify'
}

export default function StreamReview({ delta }: { delta: NonNullable<GraphPreview['delta']> }) {
  const controller = useRef<AbortController | null>(null)
  const [results, setResults] = useState<Outcome[]>([])
  const [busy, setBusy] = useState(false)
  useEffect(() => () => controller.current?.abort(), [])
  async function review() {
    const current = new AbortController()
    controller.current = current
    setBusy(true)
    setResults([])
    const timer = window.setTimeout(() => current.abort(), 10000)
    const outcomes = await Promise.all(delta.streams.map(stream => check(stream, current.signal)))
    clearTimeout(timer)
    if (controller.current === current) {
      setResults(outcomes)
      setBusy(false)
    }
  }
  return <div className="space-y-2">
    <ul aria-label="Requested stream changes" className="space-y-1">
      {delta.streams.map((stream, i) => <li className="rounded-lg bg-oz-bg p-2" key={`${stream.medium}:${stream.destination.id}`}>
        <strong>{stream.medium === 'hid' ? 'Keyboard and mouse' : stream.medium}</strong>: {stream.source.name} → {stream.destination.name} · {stream.intent}
        {results[i] && <span> · {results[i]}</span>}
        <p className="mt-1 text-xs text-oz-muted">{stream.explanation}</p>
      </li>)}
    </ul>
    {delta.preserve.length > 0 && <p>Keep unchanged: {delta.preserve.map(m => m === 'hid' ? 'keyboard and mouse' : m).join(', ')}. Current routes have not been verified.</p>}
    {delta.streams.length > 0 && <>
      <p className="text-xs text-oz-muted">Checking sends endpoint IDs and profile names to this controller. Each path is checked separately. Permissions, combined capacity and existing routes are not checked.</p>
      <button type="button" className="text-oz-primary" disabled={busy} onClick={review}>{busy ? 'Checking paths…' : 'Check stream paths'}</button>
    </>}
  </div>
}
