import { useCallback, useEffect, useMemo, useState } from 'react'
import { useParams } from 'react-router-dom'
import { apiFetch } from '../api/client'

type IrNode = {
  id: string
  role?: string
  kind?: string
  label?: string
  value?: unknown
  action_id?: string
  control_action?: {
    action:
      | 'media.play' | 'media.pause' | 'media.toggle_play_pause' | 'media.next' | 'media.previous' | 'media.seek'
      | 'audio.endpoint.volume' | 'audio.endpoint.mute' | 'audio.endpoint.toggle_mute'
      | 'audio.stream.volume' | 'audio.stream.mute' | 'audio.stream.toggle_mute'
      | 'audio.route.gain' | 'audio.route.output' | 'audio.route.channel_map' | 'audio.route.mute' | 'audio.route.toggle_mute'
      | 'audio.route.enable' | 'audio.route.disable'
      | 'audio.mix_bus.master_gain' | 'audio.mix_bus.mute'
    target: string
    session?: string
    selector?: string
    destination_id?: string
    channel_map?: number[]
    muted?: boolean
  }
  interactive?: boolean
  children?: IrNode[]
  bounds?: { x: number; y: number; width: number; height: number }
  [key: string]: unknown
}
type GraphNode = {
  kind: string
  window_id?: string
  title?: string
  bounds?: { x: number; y: number; width: number; height: number }
  widget_node_ids?: string[]
}
type Frame = {
  frame_seq: number
  app_id: string
  app_name: string
  interactive: boolean
  nodes?: IrNode[]
  graph?: { nodes?: GraphNode[] }
}
type ScreenInfo = { left: number; top: number; width: number; height: number }
type Rect = { x: number; y: number; width: number; height: number }
type ScreenDetails = { screens: Array<ScreenInfo & { isPrimary?: boolean }> }
type WindowManagement = Window & { getScreenDetails?: () => Promise<ScreenDetails> }

function getDisplayLayout(): Array<{ display_id: string; bounds: Rect }> {
  try {
    const saved = localStorage.getItem('ozma.remote-display-layout')
    if (saved) return JSON.parse(saved) as Array<{ display_id: string; bounds: Rect }>
  } catch {
    // Fall through to the current screen when layout metadata is malformed.
  }
  const details = (window as WindowManagement & { __ozmaScreenDetails?: ScreenDetails }).__ozmaScreenDetails
  if (details?.screens?.length) {
    return details.screens.map((screen, index) => ({
      display_id: `screen-${index}`,
      bounds: { x: screen.left, y: screen.top, width: screen.width, height: screen.height },
    }))
  }
  const screen = window.screen as Screen & { availLeft?: number; availTop?: number }
  return [{
    display_id: 'current-screen',
    bounds: {
      x: screen.availLeft ?? 0,
      y: screen.availTop ?? 0,
      width: screen.availWidth || screen.width,
      height: screen.availHeight || screen.height,
    },
  }]
}

export default function RemoteAppWindowPage() {
  const { appId = '', windowId = '' } = useParams()
  const [frame, setFrame] = useState<Frame | null>(null)
  const [error, setError] = useState('')
  const [actionError, setActionError] = useState('')
  const [actionNotice, setActionNotice] = useState('')
  const [screenDetailsReady, setScreenDetailsReady] = useState(false)

  const refresh = useCallback(async () => {
    const response = await apiFetch(`/api/v1/apps/${encodeURIComponent(appId)}/remote-display-ir`)
    if (!response.ok) throw new Error(`Could not load remote app (${response.status})`)
    const next = await response.json() as Frame
    setFrame(next)
  }, [appId])

  useEffect(() => {
    let live = true
    refresh().catch((cause: unknown) => {
      if (live) setError(cause instanceof Error ? cause.message : String(cause))
    })
    const wm = window as WindowManagement & { __ozmaScreenDetails?: ScreenDetails }
    if (wm.getScreenDetails) {
      wm.getScreenDetails().then((details) => {
        wm.__ozmaScreenDetails = details
        if (live) setScreenDetailsReady(true)
      }).catch(() => setScreenDetailsReady(true))
    } else {
      setScreenDetailsReady(true)
    }
    return () => { live = false }
  }, [refresh])

  const winNode = useMemo(
    () => frame?.graph?.nodes?.find((node) => node.kind === 'window' && node.window_id === windowId),
    [frame, windowId],
  )
  const selectedNodes = useMemo(() => {
    const roots = frame?.nodes ?? []
    const wanted = new Set(winNode?.widget_node_ids ?? roots.map((node) => node.id))
    return roots.filter((node) => wanted.has(node.id))
  }, [frame, winNode])

  useEffect(() => {
    if (!frame || !winNode) return
    document.title = `${winNode.title || frame.app_name} — Ozma`
  }, [frame, winNode])

  useEffect(() => {
    if (!frame || !winNode || !screenDetailsReady) return
    let last = ''
    let timer = 0
    const sendPlacement = () => {
      const placement = {
        window_id: windowId,
        frame_seq: frame.frame_seq,
        x: window.screenX,
        y: window.screenY,
        width: window.outerWidth,
        height: window.outerHeight,
        display_layout: getDisplayLayout(),
      }
      const key = JSON.stringify(placement)
      if (key === last) return
      last = key
      void apiFetch(`/api/v1/apps/${encodeURIComponent(appId)}/remote-display-ir/windows/placement`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(placement),
      }).catch(() => undefined)
    }
    const tick = () => {
      window.clearTimeout(timer)
      timer = window.setTimeout(sendPlacement, 250)
    }
    const interval = window.setInterval(tick, 500)
    window.addEventListener('resize', tick)
    return () => {
      window.clearInterval(interval)
      window.clearTimeout(timer)
      window.removeEventListener('resize', tick)
    }
  }, [appId, frame, screenDetailsReady, windowId, winNode])

  async function invoke(node: IrNode, value?: number) {
    if (!frame) return
    setActionError('')
    setActionNotice('')
    const controlAction = node.control_action
    const response = await apiFetch(`/api/v1/apps/${encodeURIComponent(appId)}/remote-display-ir/action`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        frame_seq: frame.frame_seq,
        node_id: node.id,
        action_id: node.action_id || node.id,
        params: node.params ?? {},
        ...(controlAction?.session ? { session: controlAction.session } : {}),
        ...(value === undefined ? {} : { value }),
      }),
    })
    if (!response.ok) {
      let message = `Action failed (${response.status})`
      try {
        const body = await response.json() as { detail?: string | { message?: string } }
        if (typeof body.detail === 'string') message = body.detail
        else if (body.detail?.message) message = body.detail.message
      } catch {
        // Keep the status fallback when the response is not JSON.
      }
      setActionError(message)
      return
    }
    const result = await response.json() as { next_frame?: Frame; control_result?: { ok?: boolean; outcome?: string } }
    if (result.control_result?.ok === true) {
      setActionNotice(result.control_result.outcome === 'accepted'
        ? 'Media request accepted by the target. This does not confirm playback state changed.'
        : 'Control action accepted by the target.')
    }
    if (result.next_frame) setFrame(result.next_frame)
  }

  if (error) return <main className="min-h-screen bg-zinc-950 p-8 text-red-300">{error}</main>
  if (!frame || !winNode) return <main className="min-h-screen bg-zinc-950 p-8 text-zinc-300">Loading remote window…</main>

  return (
    <main className="min-h-screen bg-zinc-950 p-5 text-zinc-100">
      <header className="mb-4 border-b border-zinc-800 pb-3">
        <p className="text-xs uppercase tracking-widest text-emerald-400">{frame.app_name}</p>
        <h1 className="text-xl font-semibold">{winNode.title || windowId}</h1>
      </header>
      {actionError && <p role="alert" className="mb-3 text-sm text-red-300">{actionError}</p>}
      {actionNotice && <p role="status" className="mb-3 text-sm text-emerald-300">{actionNotice}</p>}
      <div className="space-y-3">
        {selectedNodes.map((node) => (
          <RemoteWidget key={node.id} node={node} interactive={frame.interactive} onAction={invoke} />
        ))}
      </div>
      {!selectedNodes.length && <p className="text-sm text-zinc-500">This window has no widgets.</p>}
    </main>
  )
}

function RemoteWidget({ node, interactive, onAction }: { node: IrNode; interactive: boolean; onAction: (node: IrNode, value?: number) => void }) {
  const controlAction = node.control_action
  const initialSeek = typeof node.value === 'number' && Number.isFinite(node.value)
    ? Math.max(0, Math.min(1, node.value))
    : 0
  const [seekValue, setSeekValue] = useState(initialSeek)
  const isVolumeControl = controlAction?.action === 'audio.endpoint.volume'
    || controlAction?.action === 'audio.stream.volume'
    || controlAction?.action === 'audio.route.gain'
    || controlAction?.action === 'audio.mix_bus.master_gain'
  const role = (node.role || node.kind || 'text').toLowerCase()
  const children = node.children ?? []
  const label = node.label || String(node.value ?? '') || node.id
  const shell = 'rounded-lg border border-zinc-800 bg-zinc-900 p-4'
  if (controlAction?.action === 'media.seek' || isVolumeControl) {
    return (
      <label className={`${shell} block`}>
        <span className="mb-2 block text-sm font-medium">{label}</span>
        <input
          type="range"
          min={0}
          max={1}
          step={0.01}
          value={seekValue}
          disabled={!interactive || node.interactive === false}
          aria-label={label}
          className="w-full accent-emerald-500 disabled:opacity-60"
          onChange={(event) => setSeekValue(Number(event.currentTarget.value))}
          onPointerUp={(event) => onAction(node, Number(event.currentTarget.value))}
          onKeyUp={(event) => onAction(node, Number(event.currentTarget.value))}
        />
        {(controlAction?.action === 'audio.route.gain' || controlAction?.action === 'audio.mix_bus.master_gain') && (
          <span className="mt-1 block text-xs text-zinc-500">Saved gain: 0–1 maps to −60 to +12 dB; not applied until routing is realized.</span>
        )}
      </label>
    )
  }
  if (controlAction || role === 'button' || role === 'action' || node.action_id) {
    return <button type="button" disabled={!interactive || node.interactive === false} onClick={() => onAction(node)} className={`${shell} w-full text-left font-medium enabled:hover:border-emerald-500 disabled:opacity-60`}>{label}</button>
  }
  if (role === 'heading' || role === 'title') {
    return <section><h2 className="text-lg font-semibold">{label}</h2>{children.map((child) => <RemoteWidget key={child.id} node={child} interactive={interactive} onAction={onAction} />)}</section>
  }
  return (
    <section className={shell}>
      {node.label && <h2 className="mb-1 text-sm font-medium text-zinc-400">{node.label}</h2>}
      {node.value !== undefined && <p className="break-words text-base">{String(node.value)}</p>}
      {!node.label && node.value === undefined && <p>{label}</p>}
      {children.length > 0 && <div className="mt-3 space-y-2">{children.map((child) => <RemoteWidget key={child.id} node={child} interactive={interactive} onAction={onAction} />)}</div>}
    </section>
  )
}
