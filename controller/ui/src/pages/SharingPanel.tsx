import { useEffect, useState } from 'react'
import { apiFetch } from '../api/client'

const endpoint = '/api/v1/federation/share'
const button = 'rounded-lg border border-oz-border px-3 py-2 text-oz-text disabled:opacity-50'
const status = {
  ready: 'Review the recipient and both sources before sending.',
  queued: 'Offer queued for delivery.',
  delivered: 'Offer delivered to the recipient.',
  withdrawing: 'Withdrawing the offer.',
  withdrawn: 'Offer withdrawn.',
  revoking: 'Waiting for the receiver to confirm target revocation. Revoke locally if the peer is offline.',
  revoked: 'Receiver reports that the target revoked both grants and ended associated sessions.',
  unconfirmed: 'The offer expired before revocation was confirmed. Check the target locally.',
  expired: 'Offer expired.',
}

type Share = {
  available: true
  recipient: string
  peer_sha256?: string
  client?: string
  target: string
  window: string
  camera: string
  expires_at: number
  revision: string
  state: keyof typeof status
  can_clear?: boolean
}

type Result = Share | { available: false; picker?: boolean; blocked?: boolean; expired_revision?: string } | null

async function readShare(response: Response): Promise<Result> {
  if (response.status === 404) return null
  if (!response.ok) throw new Error('Offer status unavailable')
  return response.json()
}

export default function SharingPanel() {
  const [result, setResult] = useState<Result>()
  const share = result?.available ? result : null
  const polling = result?.available === false && result.picker === true
  const initial = result === undefined
  const [reviewed, setReviewed] = useState(false)
  const [pinVerified, setPinVerified] = useState(false)
  const [busy, setBusy] = useState(false)
  const [failed, setFailed] = useState(false)
  const [now, setNow] = useState(Date.now)

  useEffect(() => {
    if (!initial && !polling) return
    const controller = new AbortController()
    let pending = false
    async function check() {
      if (pending || (polling && document.hidden)) return
      pending = true
      try {
        const next = await readShare(await apiFetch(endpoint, { signal: controller.signal, cache: 'no-store' }))
        if (!controller.signal.aborted) {
          setNow(Date.now())
          setResult(next)
        }
      } catch {
        // Sharing is optional. An empty picker will retry on the next tick.
      } finally {
        pending = false
      }
    }
    if (initial) void check()
    const timer = polling ? window.setInterval(check, 5000) : undefined
    return () => {
      controller.abort()
      window.clearInterval(timer)
    }
  }, [initial, polling])

  const expiry = (share?.expires_at ?? 0) * 1000
  const expired = share?.state === 'expired' || now >= expiry
  useEffect(() => {
    if (expired) return
    const timer = window.setTimeout(() => setNow(Date.now()), Math.min(expiry - Date.now(), 2147483647))
    return () => window.clearTimeout(timer)
  }, [expiry, expired, now])

  const canWithdraw = share?.state === 'queued' || share?.state === 'delivered'
  const hasIdentity = share && (share.peer_sha256 !== undefined || share.client !== undefined)
  const validIdentity = typeof share?.peer_sha256 === 'string' && /^[0-9a-f]{64}$/.test(share.peer_sha256)
    && typeof share.client === 'string' && share.client.trim() !== ''
  const canSend = reviewed && (!hasIdentity || (validIdentity && pinVerified))
  async function update(action?: 'send' | 'withdraw' | 'revoke' | 'clear') {
    if (!share || busy || (action && failed)) return
    if (action === 'send' && (share.state !== 'ready' || !canSend || Date.now() >= expiry)) return
    if (action === 'withdraw' && !canWithdraw) return
    if (action === 'revoke' && (share.state !== 'delivered' || Date.now() >= expiry)) return
    if (action === 'clear' && !share.can_clear) return
    setBusy(true)
    setReviewed(false)
    setPinVerified(false)
    try {
      const response = action ? await apiFetch(`${endpoint}/${action}`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ revision: share.revision }),
      }) : await apiFetch(endpoint, { cache: 'no-store' })
      setResult(await readShare(response))
      setFailed(false)
    } catch {
      setFailed(true)
    } finally {
      setNow(Date.now())
      setBusy(false)
    }
  }

  if (result?.available === false && result.blocked) {
    const expiredRevision = result.expired_revision
    return <section role="alert" className="space-y-2 rounded-2xl border border-oz-border p-5 text-sm">
      <h2>Offer delivery blocked</h2>
      <p>Check the trusted recipient registry and private outbox. Revoke outstanding access on the target before removing a peer.</p>
      {expiredRevision && <button type="button" className={button} disabled={busy} onClick={async () => {
        setBusy(true)
        try {
          await readShare(await apiFetch(`${endpoint}/clear`, {
            method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ revision: expiredRevision }),
          }))
          setFailed(false)
        } catch { setFailed(true) } finally { setBusy(false) }
      }}>Clear expired offer</button>}
      {failed && <p>Could not clear this offer. Check the target locally.</p>}
    </section>
  }
  if (!share) return null
  return (
    <section aria-labelledby="sharing-heading" className="min-w-0 space-y-2 rounded-2xl border border-oz-border bg-oz-surface p-5 text-sm text-oz-muted">
      <h2 id="sharing-heading" className="break-words text-lg font-medium text-oz-text">Share with {share.recipient}</h2>
      {hasIdentity && (validIdentity ? (
        <div className="space-y-1 text-oz-text" style={{ overflowWrap: 'anywhere' }}>
          <p>Client: <code>{share.client}</code></p>
          <p>Pinned recipient fingerprint (SHA-256): <code className="block">{share.peer_sha256}</code></p>
          {share.state === 'ready' && !expired && (
            <label className="flex items-center gap-2">
              <input type="checkbox" checked={pinVerified} disabled={busy || failed} onChange={event => setPinVerified(event.target.checked)} />
              I’ve matched the full pinned fingerprint to the recipient’s identity through an independent, trusted channel.
            </label>
          )}
        </div>
      ) : <p role="alert">Recipient identity is incomplete or invalid. Refresh to check again.</p>)}
      <p className="break-words">Target: {share.target}</p>
      <div className="grid gap-2 break-words text-oz-text sm:grid-cols-2">
        <p>Window: {share.window}</p>
        <p>Camera: {share.camera}</p>
      </div>
      <p>View only, with no remote control. Withdrawing removes the recipient’s offer. It does not revoke grants or guarantee that live streams stop. Choose Revoke both grants while the offer is delivered, or revoke access on the target.</p>
      <p role="status">{failed ? 'Could not confirm the offer status. Refresh to check again.' : status[share.state]}{' '}
        {expired ? 'Expired' : 'Expires'} {new Date(expiry).toLocaleString()}.</p>
      {share.state === 'ready' && !expired && (
        <label className="flex items-center gap-2 text-oz-text">
          <input type="checkbox" checked={reviewed} disabled={busy || failed} onChange={event => setReviewed(event.target.checked)} />
          I’ve reviewed the recipient and both sources for view-only sharing.
        </label>
      )}
      <div className="flex flex-wrap gap-2">
        {share.state === 'ready' && <button type="button" className={button} disabled={busy || failed || expired || !canSend} onClick={() => update('send')}>Send view-only offer</button>}
        {canWithdraw && <button type="button" className={button} disabled={busy || failed} onClick={() => update('withdraw')}>Withdraw offer</button>}
        {share.state === 'delivered' && <button type="button" className={button} disabled={busy || failed || expired} onClick={() => update('revoke')}>Revoke both grants</button>}
        {share.can_clear && <button type="button" className={button} disabled={busy || failed} onClick={() => update('clear')}>Clear completed offer</button>}
        <button type="button" className={button} disabled={busy} onClick={() => update()}>Refresh offer</button>
      </div>
    </section>
  )
}
