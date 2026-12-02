import { useEffect, useState } from 'react'
import { apiFetch } from '../api/client'

type AppSummary = { app_id: string; name: string; category: string; description?: string }
type WindowNode = { window_id: string; title: string; bounds?: Rect }
type Rect = { x: number; y: number; width: number; height: number }
type RemoteFrame = {
  frame_seq: number
  graph?: { nodes?: Array<Record<string, unknown>> }
  nodes?: Array<Record<string, unknown>>
}
type ScreenInfo = { left: number; top: number; width: number; height: number }
type ScreenDetails = { screens: Array<ScreenInfo> }
type WindowManagement = Window & { getScreenDetails?: () => Promise<ScreenDetails> }

export default function RemoteAppsPage() {
  const [apps, setApps] = useState<AppSummary[]>([])
  const [selected, setSelected] = useState<AppSummary | null>(null)
  const [frame, setFrame] = useState<RemoteFrame | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  useEffect(() => {
    let live = true
    apiFetch('/api/v1/apps').then(async (response) => {
      if (!response.ok) throw new Error(`Could not list apps (${response.status})`)
      const body = await response.json() as { apps?: AppSummary[] }
      if (live) setApps(body.apps ?? [])
    }).catch((cause: unknown) => {
      if (live) setError(cause instanceof Error ? cause.message : String(cause))
    })
    return () => { live = false }
  }, [])

  async function selectApp(app: AppSummary) {
    setSelected(app)
    setFrame(null)
    setError('')
    setBusy(true)
    try {
      const response = await apiFetch(`/api/v1/apps/${encodeURIComponent(app.app_id)}/remote-display-ir`)
      if (!response.ok) throw new Error(`Could not request app (${response.status})`)
      setFrame(await response.json() as RemoteFrame)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusy(false)
    }
  }

  function openAllWindows() {
    if (!selected || !frame) return
    const windows = (frame.graph?.nodes ?? []).filter(
      (node): node is Record<string, unknown> & { window_id: string } =>
        node.kind === 'window' && typeof node.window_id === 'string',
    ) as WindowNode[]
    if (!windows.length) {
      setError('This app has no windows in its remote display graph.')
      return
    }
    const blocked: string[] = []
    const screenWindow = window as WindowManagement
    if (screenWindow.getScreenDetails) {
      void screenWindow.getScreenDetails().then((details) => {
        localStorage.setItem('ozma.remote-display-layout', JSON.stringify(
          details.screens.map((screen, index) => ({
            display_id: `screen-${index}`,
            bounds: { x: screen.left, y: screen.top, width: screen.width, height: screen.height },
          })),
        ))
      }).catch(() => undefined)
    }
    for (const win of windows) {
      const bounds = win.bounds ?? { x: 80, y: 80, width: 900, height: 650 }
      const features = [
        'popup=yes',
        `left=${Math.round(bounds.x)}`,
        `top=${Math.round(bounds.y)}`,
        `width=${Math.max(320, Math.round(bounds.width))}`,
        `height=${Math.max(240, Math.round(bounds.height))}`,
      ].join(',')
      const path = `/ui/apps/${encodeURIComponent(selected.app_id)}/windows/${encodeURIComponent(win.window_id)}`
      if (!window.open(path, '_blank', features)) blocked.push(win.title || win.window_id)
    }
    setError(blocked.length ? `The browser blocked these windows: ${blocked.join(', ')}. Allow pop-ups and try again.` : '')
  }

  function openWindow(win: WindowNode) {
    if (!selected) return
    const bounds = win.bounds ?? { x: 80, y: 80, width: 900, height: 650 }
    const features = [
      'popup=yes',
      `left=${Math.round(bounds.x)}`,
      `top=${Math.round(bounds.y)}`,
      `width=${Math.max(320, Math.round(bounds.width))}`,
      `height=${Math.max(240, Math.round(bounds.height))}`,
    ].join(',')
    const path = `/ui/apps/${encodeURIComponent(selected.app_id)}/windows/${encodeURIComponent(win.window_id)}`
    if (!window.open(path, '_blank', features)) {
      setError(`The browser blocked ${win.title || win.window_id}. Allow pop-ups and try again.`)
    }
  }

  const windowNodes = (frame?.graph?.nodes ?? []).filter(
    (node): node is Record<string, unknown> & { window_id: string } =>
      node.kind === 'window' && typeof node.window_id === 'string',
  ) as WindowNode[]

  return (
    <section className="mx-auto max-w-5xl space-y-6">
      <header>
        <h1 className="text-2xl font-semibold text-zinc-100">Remote Apps</h1>
        <p className="mt-2 text-sm text-zinc-400">Open app windows as separate desktop windows. They participate in your browser and OS task switcher.</p>
      </header>
      {error && <p role="alert" className="rounded-lg border border-red-900 bg-red-950/50 p-3 text-sm text-red-200">{error}</p>}
      <div className="grid gap-3 md:grid-cols-2">
        {apps.map((app) => (
          <button
            key={app.app_id}
            type="button"
            onClick={() => void selectApp(app)}
            className={`rounded-xl border p-4 text-left ${selected?.app_id === app.app_id ? 'border-emerald-500 bg-emerald-950/30' : 'border-zinc-800 bg-zinc-900 hover:border-zinc-600'}`}
          >
            <span className="block font-medium text-zinc-100">{app.name}</span>
            <span className="mt-1 block text-xs uppercase tracking-wide text-zinc-500">{app.category} · {app.app_id}</span>
            {app.description && <span className="mt-2 block text-sm text-zinc-400">{app.description}</span>}
          </button>
        ))}
      </div>
      {busy && <p className="text-sm text-zinc-400">Requesting the app and its windows…</p>}
      {selected && frame && (
        <div className="rounded-xl border border-zinc-800 bg-zinc-900 p-5">
          <h2 className="text-lg font-medium">{selected.name}</h2>
          <p className="mt-1 text-sm text-zinc-400">The server returned {windowNodes.length} window(s). Each opens as its own OS-switchable window.</p>
          <button type="button" onClick={openAllWindows} className="mt-4 rounded-md bg-emerald-500 px-4 py-2 text-sm font-semibold text-zinc-950 hover:bg-emerald-400">
            Open all windows
          </button>
          <div className="mt-4 space-y-2">
            {windowNodes.map((win) => (
              <div key={win.window_id} className="flex items-center justify-between rounded-md border border-zinc-800 px-3 py-2">
                <span className="text-sm">{win.title || win.window_id}</span>
                <button type="button" onClick={() => openWindow(win)} className="text-sm text-emerald-400 hover:text-emerald-300">Open window</button>
              </div>
            ))}
          </div>
        </div>
      )}
    </section>
  )
}
