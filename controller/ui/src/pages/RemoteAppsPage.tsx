import { useEffect, useRef, useState } from 'react'
import { apiFetch } from '../api/client'

type AppSummary = { app_id: string; name: string; category: string; description?: string }
type WindowNode = { window_id: string; title: string; bounds?: Rect }
type Rect = { x: number; y: number; width: number; height: number }
type RemoteFrame = {
  app_id: string
  frame_seq: number
  graph?: { nodes?: Array<Record<string, unknown>> }
  nodes?: Array<Record<string, unknown>>
}
type ScreenInfo = { left: number; top: number; width: number; height: number }
type ScreenDetails = { screens: Array<ScreenInfo> }
type WindowManagement = Window & { getScreenDetails?: () => Promise<ScreenDetails> }

function routableId(value: unknown): value is string {
  // Dot segments are normalized by the browser. React Router interprets
  // literal %2F as a slash, changing the requested identity.
  if (typeof value !== 'string' || !value.trim() || value === '.' || value === '..' || value.includes('%2F')) return false
  try {
    encodeURIComponent(value)
    return true
  } catch {
    return false
  }
}

export default function RemoteAppsPage() {
  const [apps, setApps] = useState<AppSummary[]>([])
  const [selected, setSelected] = useState<AppSummary | null>(null)
  const [frame, setFrame] = useState<RemoteFrame | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const selection = useRef(0)

  useEffect(() => {
    let live = true
    apiFetch('/api/v1/apps').then(async (response) => {
      if (!response.ok) throw new Error(`Could not list apps (${response.status})`)
      const body = await response.json() as { apps?: AppSummary[] }
      // The controller accepts a single path segment for the app ID.
      if (live) setApps((body.apps ?? []).filter(app => routableId(app.app_id) && !app.app_id.includes('/')))
    }).catch((cause: unknown) => {
      if (live) setError(cause instanceof Error ? cause.message : String(cause))
    })
    return () => { live = false }
  }, [])

  async function selectApp(app: AppSummary) {
    const request = ++selection.current
    setSelected(app)
    setFrame(null)
    setError('')
    setBusy(true)
    try {
      const response = await apiFetch(`/api/v1/apps/${encodeURIComponent(app.app_id)}/remote-display-ir`)
      if (!response.ok) throw new Error(`Could not request app (${response.status})`)
      const result = await response.json() as RemoteFrame
      if (request !== selection.current) return
      if (result.app_id !== app.app_id) throw new Error('The returned windows do not match the selected app.')
      setFrame(result)
    } catch (cause) {
      if (request === selection.current) setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      if (request === selection.current) setBusy(false)
    }
  }

  const windowNodes = (frame?.graph?.nodes ?? []).filter(
    (node): node is Record<string, unknown> & { window_id: string } =>
      node.kind === 'window' && routableId(node.window_id),
  ) as WindowNode[]

  function openAllWindows() {
    if (!selected || !windowNodes.length) return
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
    for (const win of windowNodes) {
      if (!launchWindow(selected.app_id, win)) blocked.push(win.title || win.window_id)
    }
    setError(blocked.length ? `The browser blocked these windows: ${blocked.join(', ')}. Allow pop-ups and try again.` : '')
  }

  function launchWindow(appId: string, win: WindowNode) {
    const bounds = win.bounds ?? { x: 80, y: 80, width: 900, height: 650 }
    const features = [
      'popup=yes',
      `left=${Math.round(bounds.x)}`,
      `top=${Math.round(bounds.y)}`,
      `width=${Math.max(320, Math.round(bounds.width))}`,
      `height=${Math.max(240, Math.round(bounds.height))}`,
    ].join(',')
    const path = `/ui/apps/${encodeURIComponent(appId)}/windows/${encodeURIComponent(win.window_id)}`
    return window.open(path, '_blank', features)
  }

  function openWindow(win: WindowNode) {
    if (selected && !launchWindow(selected.app_id, win)) {
      setError(`The browser blocked ${win.title || win.window_id}. Allow pop-ups and try again.`)
    }
  }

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
          <p className="mt-1 text-sm text-zinc-400">{windowNodes.length ? `${windowNodes.length} window(s) available. Each opens as its own OS-switchable window.` : 'No windows are available for this app.'}</p>
          {windowNodes.length > 0 && <button type="button" onClick={openAllWindows} className="mt-4 rounded-md bg-emerald-500 px-4 py-2 text-sm font-semibold text-zinc-950 hover:bg-emerald-400">
            Open all windows
          </button>}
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
