import { useEffect, useRef, useState } from 'react'
import { apiFetch } from '../api/client'
import { describeRoom, metricName, evidenceNeeds, factUses, type Condition } from './conditionalVideo'
import type { conditionalPreview } from './graphPreview'
import StreamReview from './StreamReview'
import { statusGraph } from './readGraph'

type Result = Awaited<ReturnType<typeof conditionalPreview>>
export default function ConditionalCheck({ condition, catalog, devices }: {
  condition: Condition | string; catalog: Parameters<typeof conditionalPreview>[1]; devices: Parameters<typeof conditionalPreview>[2]
}) {
  const [result, setResult] = useState<{ message: string; delta?: Result['delta']; details?: string[] }>()
  const [busy, setBusy] = useState(false)
  const [checkApps, setCheckApps] = useState(false)
  const request = useRef<AbortController | null>(null)
  const timer = useRef<number | undefined>(undefined)
  useEffect(() => {
    function clear() {
      window.clearTimeout(timer.current)
      request.current?.abort()
      request.current = null
    }
    function hide() {
      if (document.hidden) { clear(); setResult(undefined); setBusy(false) }
    }
    document.addEventListener('visibilitychange', hide)
    return () => { clear(); document.removeEventListener('visibilitychange', hide) }
  }, [])
  if (typeof condition === 'string') return <p>{condition}</p>
  const { display } = condition
  const { apps, declarations } = evidenceNeeds(condition)
  const nodes = 'nodes' in condition ? condition.nodes : condition.rule.kind === 'below' ? [condition.current] : [condition.current, condition.candidate]
  async function check() {
    if (typeof condition === 'string' || request.current) return
    const controller = new AbortController()
    request.current = controller
    setBusy(true)
    setResult(undefined)
    window.clearTimeout(timer.current)
    const started = performance.now()
    const timeout = window.setTimeout(() => controller.abort(), 8000)
    try {
      const available = await apiFetch('/api/v1/intent/capabilities', { cache: 'no-store', signal: controller.signal })
      const catalogue = available.ok ? await available.json() : null
      if (controller.signal.aborted || request.current !== controller) return
      const requested = checkApps ? apps : []
      let plan: ReturnType<typeof statusGraph>
      try {
        plan = statusGraph(nodes, requested, catalogue, factUses(condition))
      } catch {
        setResult({ message: 'The controller does not offer this comparison. Check device access or deselect optional app checks. No observations requested.' })
        return
      }
      const review = await apiFetch('/api/v1/intent/validate', {
        method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(plan),
        cache: 'no-store', signal: controller.signal,
      })
      const validation = review.ok ? await review.json() : null
      if (controller.signal.aborted || request.current !== controller) return
      if (validation?.valid !== true || validation.schema !== plan.schema || validation.steps !== plan.steps.length) {
        setResult({ message: 'The controller could not validate this comparison. No observations requested.' })
        return
      }
      const snapshots = await Promise.all(plan.steps[plan.goal].inputs.map(async index => {
        const step = plan.steps[index]
        const query = new URLSearchParams({ node_id: step.resource.slice(5) })
        if (step.capability.startsWith('status.apps:')) query.set('apps', step.capability.slice('status.apps:'.length))
        const response = await apiFetch(`/api/v1/intent/status?${query}`, { cache: 'no-store', signal: controller.signal })
        if (!response.ok) throw Error('Unavailable')
        const snapshot = await response.json()
        if (!requested.length) delete snapshot.desktop_apps
        else if (snapshot.desktop_apps && (!Array.isArray(snapshot.desktop_apps.found)
          || snapshot.desktop_apps.found.some((app: unknown) => typeof app !== 'string' || !requested.includes(app)))) throw Error('Unexpected evidence')
        return snapshot
      }))
      const { conditionalPreview } = await import('./graphPreview')
      const next = await conditionalPreview(condition, catalog, devices, snapshots, started)
      if (request.current !== controller || controller.signal.aborted) throw Error('Expired')
      const remaining = plan.steps[plan.goal].maxAgeMs - (performance.now() - started)
      if (remaining <= 0) { setResult({ message: 'Evidence expired. Check again.' }); return }
      setResult(next)
      timer.current = window.setTimeout(() => setResult({message: 'Evidence expired. Check again.'}), Math.min(remaining, next.validMs || 20000))
    } catch {
      controller.abort()
      if (request.current === controller) setResult({message: 'Could not verify every observation and condition. No recommendation.'})
    } finally {
      window.clearTimeout(timeout)
      if (request.current === controller) { request.current = null; setBusy(false) }
    }
  }
  return <div className="space-y-2 rounded-lg bg-oz-bg p-3">
    {'nodes' in condition ? <>
      <p>Compare {condition.room ?? 'these computers'}: {nodes.map(n => `${n.name} (${n.id})`).join(', ')}.</p>
      <p>{describeRoom(condition)}</p>
      {declarations && <p>Personal declarations may be outdated. Missing evidence stays unknown.</p>}
      {apps.length > 0 && <label className="block"><input type="checkbox" checked={checkApps} disabled={busy} onChange={e => {
        window.clearTimeout(timer.current); setResult(undefined); setCheckApps(e.target.checked)
      }} /> Also ask opted-in Linux desktops to check system executables: {apps.join(', ')}. The controller receives these names. Personal declarations remain a fallback.</label>}
      <p>Last-minute medians. Memory remaining is total minus used. TCP timing measures controller connections, not video delay or reliability.</p>
    </> : condition.rule.kind === 'overload' ? <p>Check {condition.current.name} for elevated usage and {condition.candidate.name} for recent contact. Overloaded means a one-minute median of ≥85% CPU or ≥90% memory or GPU.</p>
      : condition.rule.kind === 'lower' ? <p>Compare {condition.current.name} and {condition.candidate.name}. Preview the one with lower median {metricName(condition.rule.metric)} usage over the last minute.</p>
      : <p>Preview {condition.current.name} only if its one-minute median {metricName(condition.rule.metric)} usage is below {condition.rule.limit}%.</p>}
    <p>Each named node must have been seen within 60 seconds. The reporting node may differ from the attached computer.</p>
    {display && <p>Preview video on {display.name} only. This cannot migrate applications, audio, input or a session. Contact does not establish stream availability.</p>}
    <button type="button" disabled={busy} className="text-oz-primary" onClick={check}>{busy ? 'Checking…' : 'nodes' in condition ? (condition.room ? 'Compare room computers' : 'Compare computers') : nodes.length === 1 ? 'Check condition' : 'Check both nodes'}</button>
    {result && <p>{result.message}</p>}
    {result?.details?.map(line => <p key={line}>{line}</p>)}
    {result?.delta && <StreamReview delta={result.delta} />}
  </div>
}
