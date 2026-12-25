import { useEffect, useRef, useState } from 'react'
import { apiFetch } from '../api/client'

export interface ContinueWatchingItem {
  work_id: string
  edition_id: string
  position_ms: number
  duration_ms: number
  updated_at: string
  title: string
  provider: string
  provider_item_id: string
  media_type: string
}

interface ContinueWatchingProps {
  refreshOnReturn: boolean
  onSelect: (item: ContinueWatchingItem) => void
  disabled?: boolean
}

async function responseError(response: Response): Promise<Error> {
  let message = `${response.status} ${response.statusText}`
  try {
    const body = await response.json() as { detail?: string | { message?: string } }
    if (typeof body.detail === 'string') message = body.detail
    else if (body.detail?.message) message = body.detail.message
  } catch { /* Keep the HTTP status as the useful fallback. */ }
  return new Error(message)
}

function progressLabel(item: ContinueWatchingItem): string {
  if (item.duration_ms <= 0) return 'In progress'
  const fraction = Math.min(1, Math.max(0, item.position_ms / item.duration_ms))
  return `${Math.round(fraction * 100)}% watched`
}

export default function ContinueWatching({
  refreshOnReturn,
  onSelect,
  disabled = false,
}: ContinueWatchingProps) {
  const [items, setItems] = useState<ContinueWatchingItem[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [reloadKey, setReloadKey] = useState(0)
  const pendingReturn = useRef(false)

  useEffect(() => {
    if (!refreshOnReturn) {
      pendingReturn.current = false
      return
    }
    // A tab switch can emit both visibilitychange and focus, in either order.
    // Consume one return only after the document is visible and focused.
    let away = document.hidden || !document.hasFocus()
    const leave = () => { away = true }
    const check = () => {
      if (document.hidden || !document.hasFocus()) {
        away = true
      } else if (away) {
        away = false
        if (loading) pendingReturn.current = true
        else setReloadKey(key => key + 1)
      }
    }
    window.addEventListener('blur', leave)
    window.addEventListener('focus', check)
    document.addEventListener('visibilitychange', check)
    return () => {
      window.removeEventListener('blur', leave)
      window.removeEventListener('focus', check)
      document.removeEventListener('visibilitychange', check)
    }
  }, [refreshOnReturn, loading])

  useEffect(() => {
    let cancelled = false
    const controller = new AbortController()
    async function load() {
      setLoading(true)
      setError(null)
      try {
        const response = await apiFetch('/api/v1/media/continue-watching', {
          signal: controller.signal,
        })
        if (!response.ok) throw await responseError(response)
        const result = await response.json() as { items?: ContinueWatchingItem[] }
        if (!cancelled && !pendingReturn.current) setItems(Array.isArray(result.items) ? result.items : [])
      } catch (reason) {
        if (cancelled) return
        setItems([])
        setError(reason instanceof Error ? reason.message : 'Could not load continue watching.')
      } finally {
        if (!cancelled) {
          const refresh = pendingReturn.current && !document.hidden && document.hasFocus()
          pendingReturn.current = false
          if (refresh) setReloadKey(key => key + 1)
          else setLoading(false)
        }
      }
    }
    void load()
    return () => {
      cancelled = true
      controller.abort()
    }
  }, [reloadKey])

  return (
    <section aria-labelledby="media-continue-watching-heading" className="space-y-3 rounded-md border border-zinc-800 p-4">
      <div className="flex items-start justify-between gap-4">
        <div>
          <h2 id="media-continue-watching-heading" className="font-medium text-oz-text">Continue Watching</h2>
          <p className="text-xs text-oz-muted">Resume unwatched items from your own library with a current playback grant.</p>
        </div>
        <button
          type="button" disabled={loading} onClick={() => setReloadKey(key => key + 1)}
          className="shrink-0 rounded-md border border-zinc-700 px-3 py-1.5 text-xs text-zinc-300 disabled:opacity-40"
        >Refresh</button>
      </div>
      {loading && <p role="status" className="text-xs text-oz-muted">Loading continue watching…</p>}
      {error && (
        <p role="alert" className="text-xs text-red-300">{error}</p>
      )}
      {!loading && !error && items.length === 0 && (
        <p className="text-xs text-oz-muted">Nothing in progress.</p>
      )}
      {items.length > 0 && (
        <ul aria-label="Continue watching" className="divide-y divide-zinc-800 rounded-md border border-zinc-800">
          {items.map(item => (
            <li key={`${item.work_id}:${item.edition_id}`} className="flex items-center justify-between gap-4 p-3">
              <div className="min-w-0">
                <div className="truncate text-sm text-oz-text">{item.title}</div>
                <div className="text-xs text-oz-muted">
                  {item.media_type} · {item.provider} · {progressLabel(item)}
                </div>
              </div>
              <button
                type="button" disabled={disabled} onClick={() => onSelect(item)}
                className="shrink-0 rounded-md border border-emerald-700 px-3 py-1.5 text-sm text-emerald-300 hover:bg-emerald-950 disabled:opacity-40"
              >Resume</button>
            </li>
          ))}
        </ul>
      )}
    </section>
  )
}
