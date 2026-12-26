import { useEffect, useRef, useState } from 'react'
import { apiFetch } from '../api/client'
import {
  ManagedKodiReceiverClient,
  type KodiReceiverAction,
  type KodiReceiverState,
} from '../media/kodiReceiver'

interface ManagedKodiReceiverProps {
  pendingOffer: { offer_id: string } | null
  localPlaybackActive: boolean
  localStartPending?: boolean
  onRemoteBoundChange?: (bound: boolean) => void
}

function formatReceiverPosition(positionMs: number | null): string {
  if (positionMs === null || !Number.isFinite(positionMs) || positionMs < 0) return '—'
  const seconds = Math.floor(positionMs / 1000)
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`
}

export default function ManagedKodiReceiver({
  pendingOffer,
  localPlaybackActive,
  localStartPending = false,
  onRemoteBoundChange,
}: ManagedKodiReceiverProps) {
  const clientRef = useRef<ManagedKodiReceiverClient | null>(null)
  const [state, setState] = useState<KodiReceiverState | null>(null)
  const [seekSeconds, setSeekSeconds] = useState('')
  const onRemoteBoundChangeRef = useRef(onRemoteBoundChange)
  onRemoteBoundChangeRef.current = onRemoteBoundChange

  useEffect(() => {
    let disposed = false
    const client = new ManagedKodiReceiverClient({
      fetchImpl: (input, init) => apiFetch(input, init),
      onChange: next => {
        if (disposed) return
        setState(next)
        // Reserve the handoff while Play is unanswered, including before a binding exists.
        onRemoteBoundChangeRef.current?.(next.remoteBound || next.busyAction === 'play')
      },
    })
    clientRef.current = client
    setState(client.getState())
    // Mount performs only the discovery GET.  No effect or control is sent
    // merely because the component rendered.
    void client.discover()
    return () => {
      disposed = true
      client.dispose()
      clientRef.current = null
    }
  }, [])

  if (
    !state
    || state.infoStatus === 'idle'
    || state.infoStatus === 'loading'
    || state.infoStatus === 'hidden'
  ) {
    return null
  }

  if (!state.info) {
    return (
      <section
        aria-labelledby="media-kodi-receiver-heading"
        className="space-y-2 rounded-md border border-zinc-800 p-4"
      >
        <h2 id="media-kodi-receiver-heading" className="font-medium text-oz-text">
          Managed Kodi receiver
        </h2>
        <p role="alert" className="text-xs text-red-300">
          {state.infoError ?? 'Managed Kodi receiver is unavailable.'}
        </p>
      </section>
    )
  }

  const info = state.info
  const observation = state.observation
  const controlsVisible = state.bound !== null || state.snapshot !== null || state.stale
  const seekValue = Number(seekSeconds)
  const seekValid = seekSeconds.trim() !== ''
    && Number.isSafeInteger(seekValue)
    && seekValue >= 0
  const playDisabled = !pendingOffer
    || localStartPending
    || localPlaybackActive
    || !state.canPlay
    || state.infoStatus !== 'available'

  const handlePlay = () => {
    const client = clientRef.current
    if (!client || !pendingOffer || playDisabled) return
    void client.play(pendingOffer.offer_id, { localActive: localPlaybackActive })
  }

  const handleControl = (action: KodiReceiverAction) => {
    const client = clientRef.current
    if (!client) return
    void client.control(action)
  }

  const handleSeek = () => {
    const client = clientRef.current
    if (!client || !seekValid) return
    void client.control('seek', { positionSeconds: seekValue })
  }

  return (
    <section
      aria-labelledby="media-kodi-receiver-heading"
      className="space-y-3 rounded-md border border-zinc-800 p-4"
    >
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h2 id="media-kodi-receiver-heading" className="font-medium text-oz-text">
            Managed Kodi receiver
          </h2>
          <p className="text-xs text-oz-muted">
            Server-managed receiver: {info.device_id} · target {info.target}
          </p>
        </div>
        <div className="flex flex-wrap items-end gap-2">
          <span className="text-xs text-oz-muted">
            {pendingOffer ? `Selected offer ${pendingOffer.offer_id}` : 'Select an offer to send to the receiver.'}
          </span>
          <button
            type="button"
            disabled={playDisabled}
            onClick={handlePlay}
            className="rounded-md bg-emerald-500 px-4 py-2 font-medium text-zinc-950 disabled:opacity-40"
          >Play on {info.device_id}</button>
        </div>
      </div>

      {localPlaybackActive && (
        <p className="text-xs text-amber-300">
          Local playback is active. Stop local playback before sending the selected offer to the receiver.
        </p>
      )}
      {state.playOutcomeUnknown && (
        <p role="alert" className="text-xs text-amber-300">
          The last receiver play outcome is unknown. It will not be retried automatically; check the receiver before reloading.
        </p>
      )}
      {state.stale && (
        <p role="alert" className="text-xs text-amber-300">
          This receiver session is stale. Controls are disabled; start a new receiver session to continue.
        </p>
      )}
      {state.ambiguousEffect && (
        <p role="alert" className="text-xs text-amber-300">
          A previous receiver control outcome is unknown. It will not be retried automatically; observe the receiver before sending another control.
        </p>
      )}
      {state.error && (
        <p role="alert" className="text-xs text-red-300">{state.error}</p>
      )}
      {state.busy && (
        <p role="status" className="text-xs text-oz-muted">
          Waiting for receiver response{state.busyAction ? ` (${state.busyAction})` : ''}…
        </p>
      )}

      {controlsVisible && (
        <div className="space-y-3 rounded-md border border-zinc-800 bg-zinc-950/40 p-3">
          <div className="space-y-1">
            <h3 className="text-sm font-medium text-oz-text">Receiver playback</h3>
            {state.bound ? (
              <p className="text-xs text-oz-muted">
                Session {state.bound.sessionId} · generation {state.bound.generation} · offer {state.bound.offerId}
              </p>
            ) : state.stale ? (
              <p className="text-xs text-oz-muted">Session stale — controls disabled.</p>
            ) : (
              <p className="text-xs text-oz-muted">Session inactive.</p>
            )}
            {state.heartbeatActive && (
              <p className="text-xs text-oz-muted">Heartbeat active every 20 seconds for this session.</p>
            )}
          </div>

          {observation ? (
            <p role="status" aria-live="polite" className="text-sm text-oz-text">
              Confirmed receiver feedback: {observation.state}
              {observation.positionMs !== null ? ` · position ${formatReceiverPosition(observation.positionMs)}` : ''}
              {observation.speed !== null ? ` · speed ${observation.speed}` : ''}
              {observation.playerId !== null ? ` · player ${observation.playerId}` : ''}
            </p>
          ) : state.confirmedStopped ? (
            <p role="status" aria-live="polite" className="text-sm text-oz-text">
              Confirmed receiver state: stopped.
            </p>
          ) : state.bound ? (
            <p className="text-xs text-oz-muted">
              Waiting for confirmed receiver feedback; unconfirmed observations are not displayed.
            </p>
          ) : null}

          <div className="flex flex-wrap gap-2">
            <button
              type="button"
              disabled={!state.canEffect || observation?.state === 'paused'}
              onClick={() => handleControl('pause')}
              className="rounded-md border border-zinc-700 px-4 py-2 text-sm text-zinc-200 disabled:opacity-40"
            >Pause Kodi</button>
            <button
              type="button"
              disabled={!state.canEffect || observation?.state === 'playing'}
              onClick={() => handleControl('resume')}
              className="rounded-md border border-zinc-700 px-4 py-2 text-sm text-zinc-200 disabled:opacity-40"
            >Resume Kodi</button>
            <button
              type="button"
              disabled={!state.canObserve}
              onClick={() => handleControl('observe')}
              className="rounded-md border border-zinc-700 px-4 py-2 text-sm text-zinc-200 disabled:opacity-40"
            >Observe Kodi</button>
            <button
              type="button"
              disabled={!state.canEffect}
              onClick={() => handleControl('stop')}
              className="rounded-md border border-red-800 px-4 py-2 text-sm text-red-300 disabled:opacity-40"
            >Stop Kodi</button>
          </div>

          <div className="flex flex-wrap items-end gap-2">
            <label className="flex flex-col gap-1 text-xs text-oz-muted">
              Seek position (seconds)
              <input
                type="number"
                min={0}
                step={1}
                aria-label="Kodi seek position in seconds"
                value={seekSeconds}
                disabled={!state.canEffect}
                onChange={event => setSeekSeconds(event.target.value)}
                className="w-36 rounded-md border border-zinc-700 bg-zinc-900 px-3 py-2 text-sm text-oz-text disabled:opacity-50"
              />
            </label>
            <button
              type="button"
              disabled={!state.canEffect || !seekValid}
              onClick={handleSeek}
              className="rounded-md border border-zinc-700 px-4 py-2 text-sm text-zinc-200 disabled:opacity-40"
            >Seek Kodi</button>
          </div>
        </div>
      )}
    </section>
  )
}
