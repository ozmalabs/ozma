import { useEffect, useRef, useState } from 'react'
import { apiFetch } from '../api/client'

type Device = { id: string; name?: string; ports?: Array<{ direction?: string; media_type?: string }> }
type Snapshot = { origin?: Device; focus?: Device; previous?: Device; location?: string; activeRoutes?: number }

// Controller focus isn't proof of what a particular person is viewing or controlling.
// Keep the two evidence sources separate even when the IDs happen to match.
function resolve(data: unknown, devices: Device[]): Snapshot {
  if (!data || typeof data !== 'object' || !('origin_device_id' in data) || !('active_device_id' in data)) {
    throw Error('No context response')
  }
  function device(id: unknown) {
    if (typeof id !== 'string' || !id) return undefined
    const matches = devices.filter(d => d.id === `node:${id}`)
    return matches.length === 1 && matches[0].name ? matches[0] : undefined
  }
  const origin = device(data.origin_device_id)
  const location = origin && 'location' in data && typeof data.location === 'string' ? data.location : undefined
  const routes = 'routes' in data ? data.routes : null
  const count = routes && typeof routes === 'object' && 'evidence' in routes && routes.evidence === 'stream_router.active' && 'active_route_count' in routes ? routes.active_route_count : null
  const activeRoutes = typeof count === 'number' && Number.isSafeInteger(count) && count >= 0 ? count : undefined
  const focus = device(data.active_device_id)
  const last = 'focus_history' in data && Array.isArray(data.focus_history) ? data.focus_history[0] : null
  const previous = focus && last?.evidence === 'controller.active_node_changed' && typeof last.to_node_id === 'string'
    && `node:${last.to_node_id}` === focus.id && typeof last.from_node_id === 'string'
    ? device(last.from_node_id) : undefined
  return { origin, location, focus, previous, activeRoutes }
}

export function ControllerContext({ devices, useOrigin, useFocus }: {
  devices: Device[]
  useOrigin: (id: string) => void
  useFocus: (id: string) => void
}) {
  const [snapshot, setSnapshot] = useState<Snapshot>()
  const [status, setStatus] = useState('')
  const pending = useRef<AbortController | null>(null)
  useEffect(() => {
    setSnapshot(undefined)
    setStatus('')
    return () => { pending.current?.abort(); pending.current = null }
  }, [devices])
  useEffect(() => {
    if (!snapshot) return
    const timer = window.setTimeout(() => {
      setSnapshot(undefined)
      setStatus('Snapshot expired. Refresh to see current controller state.')
    }, 30000)
    return () => window.clearTimeout(timer)
  }, [snapshot])

  async function refresh() {
    pending.current?.abort()
    const request = new AbortController()
    pending.current = request
    setSnapshot(undefined)
    setStatus('Reading controller state…')
    const timeout = window.setTimeout(() => request.abort(), 8000)
    try {
      const response = await apiFetch('/api/v1/intent/context', { cache: 'no-store', signal: request.signal })
      if (!response.ok) throw Error('Context unavailable')
      const result = resolve(await response.json(), devices)
      if (pending.current === request) {
        setSnapshot(result)
        setStatus('')
      }
    } catch {
      if (pending.current === request) setStatus('Controller context unavailable. Local preview is still available.')
    } finally {
      window.clearTimeout(timeout)
      if (pending.current === request) pending.current = null
    }
  }
  const { origin, focus, location } = snapshot ?? {}
  return <div className="w-full space-y-1">
    <button type="button" className="text-oz-primary" onClick={refresh}>Check controller context</button>
    {status && <p role="status">{status}</p>}
    {snapshot && <div className="space-y-1 rounded-lg bg-oz-bg p-3">
      <p>Request origin: {origin?.name ?? 'Unknown'}{location && ` · ${location}`}</p>
      {origin?.ports?.some(p => p.direction === 'sink' && p.media_type === 'video') &&
        <button type="button" className="text-oz-primary" onClick={() => useOrigin(origin.id)}>Set this origin as “Here”</button>}
      <p>Controller focus: {focus?.name ?? 'Unknown'}</p>
      {snapshot.activeRoutes !== undefined && <p>Active controller streams: {snapshot.activeRoutes}. Delivery and connected devices are unverified.</p>}
      {focus?.ports?.some(p => p.direction === 'source' && p.media_type === 'video') &&
        <button type="button" className="text-oz-primary" onClick={() => useFocus(focus.id)}>Use {focus.name} as the video source</button>}
      {snapshot.previous && <p>Previous controller focus: {snapshot.previous.name}. This does not establish where a picture was displayed.</p>}
      {snapshot.previous?.ports?.some(p => p.direction === 'source' && p.media_type === 'video') &&
        <button type="button" className="text-oz-primary" onClick={() => useFocus(snapshot.previous!.id)}>Use {snapshot.previous.name} as the video source</button>}
    </div>}
  </div>
}
