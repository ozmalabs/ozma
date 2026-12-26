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

const bindingDenial = 'Media playback is not bound to this authenticated user'
const failures = {
  unbound: `${bindingDenial}. Check your account, then select Refresh to retry.`,
  access: 'You don’t have access to this watch history. Check your account, then select Refresh to retry.',
  offline: 'You appear to be offline. Reconnect, then retry.',
  unavailable: 'Could not load watch history. Check your connection or retry later.',
}

function isWatchingItem(item: unknown): item is ContinueWatchingItem {
  if (!item || typeof item !== 'object') return false
  const row = item as Record<string, unknown>
  return ['title', 'provider', 'provider_item_id', 'media_type', 'work_id', 'edition_id', 'updated_at']
    .every(key => typeof row[key] === 'string') &&
    Number.isFinite(row.position_ms) && Number.isFinite(row.duration_ms)
}

function progressLabel(item: ContinueWatchingItem): string {
  if (item.duration_ms <= 0) return 'In progress'
  const fraction = Math.min(1, Math.max(0, item.position_ms / item.duration_ms))
  const seconds = Math.floor(Math.max(0, item.position_ms) / 1000)
  return `${Math.round(fraction * 100)}% watched · Last position ${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`
}

function savedLabel(updatedAt: string): string {
  const saved = new Date(updatedAt)
  return Number.isFinite(saved.getTime()) ? `Progress saved ${saved.toLocaleString()}` : ''
}

export default function ContinueWatching({
  refreshOnReturn,
  onSelect,
  disabled = false,
}: ContinueWatchingProps) {
  const [items, setItems] = useState<ContinueWatchingItem[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<keyof typeof failures | null>(null)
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
      setItems([])
      try {
        const response = await apiFetch('/api/v1/media/continue-watching', {
          signal: controller.signal,
        })
        if (cancelled) return
        if (!response.ok) {
          if (response.status === 403) {
            const body = await response.json().catch(() => null)
            if (!cancelled) setError(body?.detail === bindingDenial ? 'unbound' : 'access')
          } else {
            setError(response.status === 401 ? 'access' : 'unavailable')
          }
          return
        }
        const result = await response.json() as { items?: ContinueWatchingItem[] }
        if (!Array.isArray(result.items) || !result.items.every(isWatchingItem)) {
          throw new Error('Invalid watch history')
        }
        // While a foreground refresh is queued, loading keeps this reply hidden.
        if (!cancelled) setItems(result.items)
      } catch {
        if (!cancelled) setError(navigator.onLine === false ? 'offline' : 'unavailable')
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
          <p className="text-xs text-oz-muted">Pick up where you left off. Choose Resume to prepare playback, then review your options before starting.</p>
        </div>
        <button
          type="button" disabled={loading} onClick={() => setReloadKey(key => key + 1)}
          className="shrink-0 rounded-md border border-zinc-700 px-3 py-1.5 text-xs text-zinc-300 disabled:opacity-40"
        >{!loading && (error === 'offline' || error === 'unavailable') ? 'Retry' : 'Refresh'}</button>
      </div>
      {loading && <p role="status" className="text-xs text-oz-muted">Loading watch history…</p>}
      {!loading && error && (
        <p role="alert" className="text-xs text-red-300">{failures[error]}</p>
      )}
      {!loading && !error && items.length === 0 && (
        <p role="status" className="text-xs text-oz-muted"><span>Nothing in progress.</span> Browse the catalog to start watching.</p>
      )}
      {!loading && items.length > 0 && (
        <ul aria-label="Continue watching" className="divide-y divide-zinc-800 rounded-md border border-zinc-800">
          {items.map((item, index) => (
            <li key={`${item.work_id}:${item.edition_id}`} className="flex flex-wrap items-center justify-between gap-4 p-3">
              <div className="min-w-0 break-words">
                <div id={`media-continue-choice-${index}`}>
                  <div className="text-sm text-oz-text">{item.title}</div>
                  <div className="text-xs text-oz-muted">
                    Choice {index + 1} · {item.media_type} · {item.provider} · {progressLabel(item)}
                  </div>
                  <div className="text-xs text-oz-muted">{savedLabel(item.updated_at)}</div>
                </div>
              </div>
              <button
                type="button" disabled={disabled} onClick={() => onSelect(item)}
                aria-describedby={`media-continue-choice-${index}`}
                className="shrink-0 rounded-md border border-emerald-700 px-3 py-1.5 text-sm text-emerald-300 hover:border-emerald-600 hover:bg-emerald-950 disabled:opacity-40"
              >Resume</button>
            </li>
          ))}
        </ul>
      )}
    </section>
  )
}
