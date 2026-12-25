// Keep only a warning across navigation in this tab. Never restore a plan,
// an acceptance action, or a session from browser storage.
export const recoveryKey = 'ozma_setup_unconfirmed'
export type Recovery = { target: string; expires: number; reason?: string; retry?: boolean }

export function readRecovery(): Recovery | null {
  try {
    const raw = sessionStorage.getItem(recoveryKey)
    if (!raw) return null
    const value = JSON.parse(raw)
    if (typeof value.target === 'string' && Number.isFinite(value.expires)) {
      return { target: value.target, expires: value.expires }
    }
  } catch {
    // An unreadable warning is not evidence that a previous request ended.
  }
  return { target: 'the original computer', expires: Infinity }
}

export function SetupRecovery({ recovery, expired, canRetry, onRetry, onResolve }: {
  recovery: Recovery
  expired: boolean
  canRetry: boolean
  onRetry: () => void
  onResolve: () => void
}) {
  const validTime = Number.isFinite(recovery.expires)
  return <div role="alert" id="setup-recovery" tabIndex={-1} aria-labelledby="recovery-target" className="mt-4 space-y-2 rounded-lg border border-amber-400/30 p-4 text-sm text-amber-100">
    <p id="recovery-target">Access request unconfirmed on <strong>{recovery.target}</strong>. A request may already exist.</p>
    {recovery.reason && <p>{recovery.reason}</p>}
    {recovery.retry && canRetry && !expired && <>
      <p>You can retry this exact plan once. If the first request never arrived, this can submit it.</p>
      <button type="button" id="setup-retry" aria-describedby="recovery-target" className="rounded border px-3 py-2"
        onFocus={event => {
          // Tabbing back after reselecting the computer can center Retry alone.
          const button = event.currentTarget
          const pane = button.closest('main')
          const target = document.getElementById('recovery-target')
          if (!pane || !target) return
          const top = target.getBoundingClientRect().top
          const offset = top - pane.getBoundingClientRect().top
          if (offset < 0 && button.getBoundingClientRect().bottom - top + 16 <= pane.clientHeight) {
            pane.scrollBy({ top: offset - 8 })
          }
        }} onClick={onRetry}>Retry same plan</button>
    </>}
    <p>{!validTime ? 'Cannot verify the original expiry. Stop here.' : expired ? 'The original preview expired.' : `Wait until the original preview expires at ${new Date(recovery.expires).toLocaleString()}.`} Wait for all requests to finish. Then ask the operator of the original computer to check for the request, deny it if pending or end its session. If unsure, stop here.</p>
    {validTime && expired && <>
      <p>After verification, clear this warning and check a fresh plan separately.</p>
      <button type="button" aria-describedby="recovery-target" className="rounded border px-3 py-2" onClick={onResolve}>I verified the request is resolved</button>
    </>}
  </div>
}
