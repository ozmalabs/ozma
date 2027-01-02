import { useEffect, useId, useState } from 'react'
import { apiFetch } from '../api/client'

type Pair = {
  available: true
  target: string
  window: string
  camera: string
  expires_at: number
  revision: string
  can_launch?: boolean
  state: 'offered' | 'pending' | 'approved' | 'active' | 'ended' | 'unconfirmed'
}

const status = {
  offered: 'Review both sources before requesting access.',
  pending: 'Waiting for the target to approve both sources.',
  approved: 'The target approved both sources.',
  active: 'Receiver access is active.',
  ended: 'Receiver access has ended.',
  unconfirmed: 'The target may have received the request. Ask the target operator to revoke the pair before replacing it.',
}
type Inbox = { sender: string }
const pairEndpoint = '/api/v1/federation/pair'
const discoveryInterval = 5000
const button = 'rounded-lg border border-oz-border px-3 py-2 text-oz-text disabled:opacity-50'

async function readStatus(response: Response): Promise<Pair | { available: false; inboxes?: Inbox[] }> {
  if (response.status === 404) return { available: false }
  if (!response.ok) throw new Error('Pair status unavailable')
  return response.json()
}

export default function ReceivingPanel() {
  const [inboxes, setInboxes] = useState<Inbox[] | null>(null)
  if (!inboxes) return <ReceivingCard onInboxes={setInboxes} />
  return <>{inboxes.map(({ sender }) => <ReceivingCard key={sender} sender={sender} />)}</>
}

function ReceivingCard({ sender, onInboxes }: { sender?: string; onInboxes?: (inboxes: Inbox[]) => void }) {
  const headingId = useId()
  const endpoint = sender ? `${pairEndpoint}/inbox/${encodeURIComponent(sender)}` : pairEndpoint
  const [pair, setPair] = useState<Pair | null>(null)
  const [busy, setBusy] = useState(false)
  const [failed, setFailed] = useState(false)
  const [launchRequested, setLaunchRequested] = useState(false)
  const [now, setNow] = useState(Date.now)

  useEffect(() => {
    if (pair) return
    let timer: number | undefined
    let request: AbortController | undefined
    let nextCheck = 0

    async function discover() {
      const controller = new AbortController()
      request = controller
      nextCheck = Date.now() + discoveryInterval
      try {
        const found = await readStatus(await apiFetch(endpoint, { signal: controller.signal, cache: 'no-store' }))
        if (controller.signal.aborted) return
        if (found.available) {
          setNow(Date.now())
          setPair(found)
          return
        }
        if (onInboxes && found.inboxes?.length) {
          onInboxes(found.inboxes)
          return
        }
      } catch {
        // Optional feature; retry quietly while Setup is visible.
        if (controller.signal.aborted) return
      }
      timer = window.setTimeout(discover, discoveryInterval)
    }

    function onVisibilityChange() {
      window.clearTimeout(timer)
      request?.abort()
      if (!document.hidden) timer = window.setTimeout(discover, Math.max(0, nextCheck - Date.now()))
    }
    document.addEventListener('visibilitychange', onVisibilityChange)
    onVisibilityChange()
    return () => {
      document.removeEventListener('visibilitychange', onVisibilityChange)
      window.clearTimeout(timer)
      request?.abort()
    }
  }, [pair, endpoint, onInboxes])

  const expiry = (pair?.expires_at ?? 0) * 1000
  const expired = now >= expiry
  useEffect(() => {
    if (expired) return
    const timer = window.setTimeout(() => setNow(Date.now()), Math.min(expiry - Date.now(), 2147483647))
    return () => window.clearTimeout(timer)
  }, [expiry, expired, now])

  async function update(action?: 'request' | 'start' | 'stop' | 'launch') {
    if (!pair || busy) return
    if (action && action !== 'stop' && Date.now() >= expiry) return
    setBusy(true)
    try {
      const response = action ? await apiFetch(`${endpoint}/${action}`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ revision: pair.revision }),
      }) : await apiFetch(endpoint, { cache: 'no-store' })
      const result = await readStatus(response)
      const next = result.available ? result : null
      setLaunchRequested(next?.state === 'active' && next.revision === pair.revision &&
        next.can_launch === false && (action === 'launch' || launchRequested))
      setPair(next)
      setFailed(false)
    } catch {
      setFailed(true)
    } finally {
      setNow(Date.now())
      setBusy(false)
    }
  }

  const source = sender ? `${sender} (${pair?.target})` : pair?.target
  const notification = (
    <div role="status" aria-live="polite" className="sr-only">
      {pair?.state === 'offered' && !expired && `New view-only offer from ${source}. Review both sources.`}
    </div>
  )
  const panel = pair && (
    <section aria-labelledby={headingId} className="space-y-2 rounded-2xl border border-oz-border bg-oz-surface p-5 text-sm text-oz-muted">
      <h2 id={headingId} className="break-words text-lg font-medium text-oz-text">Receive from {source}</h2>
      <div className="grid gap-2 break-words text-oz-text sm:grid-cols-2">
        <p>Window: {pair.window}</p>
        <p>Camera: {pair.camera}</p>
      </div>
      <p>View only, with no remote control. Start authorizes a separate native QUIC receiver. It won’t launch a viewer or play media in this browser.</p>
      {launchRequested && <p role="status">Native viewer launch requested. Check the viewer to confirm playback.</p>}
      <p role="status">{failed ? 'Could not confirm access. Refresh to check the latest status.' : status[pair.state]}{' '}
        {expired ? 'Expired' : 'Expires'} {new Date(expiry).toLocaleString()}.</p>
      <div className="flex flex-wrap gap-2">
        {pair.state === 'offered' && <button type="button" className={button} disabled={busy || expired || failed} onClick={() => update('request')}>Request view only for both</button>}
        {pair.state === 'approved' && <button type="button" className={button} disabled={busy || expired || failed} onClick={() => update('start')}>Start receiver access</button>}
        {pair.state === 'active' && pair.can_launch === true && <button type="button" className={button} disabled={busy || expired || failed} onClick={() => update('launch')}>Open native viewer</button>}
        {pair.state === 'active' && <button type="button" className={button} disabled={busy} onClick={() => update('stop')}>Stop receiver access</button>}
        {(pair.state === 'pending' || pair.state === 'approved') && <button type="button" className={button} disabled={busy} onClick={() => update('stop')}>Cancel request</button>}
        <button type="button" className={button} disabled={busy} onClick={() => update()}>Refresh target consent</button>
      </div>
    </section>
  )
  return <>{notification}{panel}</>
}
