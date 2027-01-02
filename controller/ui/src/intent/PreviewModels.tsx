import { useEffect, useState } from 'react'
import { CompactPreview } from './compactPreview'
import { webModelPack } from '@ozma/sdk/inference-web'
import { compactPack } from './modelCatalog'

type Mode = 'auto' | 'mini' | 'compact'
const preference = 'ozma.preview.model.v1'

function initialMode(): Mode {
  try {
    const value = localStorage.getItem(preference)
    return value === 'compact' || value === 'mini' ? value : 'auto'
  } catch { return 'auto' }
}

export function usePreviewModels() {
  const [mode, setMode] = useState(initialMode)
  const [model, setModel] = useState<CompactPreview | null>(null)
  const [installed, setInstalled] = useState(false)
  const [busy, setBusy] = useState(true)
  const [remember, setRemember] = useState(false)
  const [message, setMessage] = useState('')
  const [attempt, setAttempt] = useState(0)
  const [source, setSource] = useState<Blob | 'download' | 'saved' | 'remove'>('saved')

  function choose(next: Mode) {
    setModel(null)
    setSource('saved')
    setMode(next)
    try { localStorage.setItem(preference, next) } catch { /* Session-only preference. */ }
  }

  useEffect(() => {
    const abort = new AbortController()
    const active = () => !abort.signal.aborted
    setBusy(true)
    setMessage('')
    async function activate() {
      const manager = webModelPack(compactPack, {
        origin: location.origin, storage: window.caches,
        memoryGiB: (navigator as Navigator & { deviceMemory?: number }).deviceMemory,
        threads: navigator.hardwareConcurrency, clock: () => performance.now(),
      }, () => new CompactPreview())
      if (source === 'remove') {
        await manager.remove()
        if (active()) {
          setInstalled(false)
          choose('auto')
        }
        return
      }
      if (!window.crypto?.subtle) return
      const result = await manager.activate({ source, signal: abort.signal, persist: source !== 'saved' && remember,
        mode: mode === 'mini' ? 'bundled' : mode === 'auto' ? 'auto' : 'explicit' })
      if (!active()) return
      setInstalled(result.installed)
      if (result.reason === 'missing' && mode === 'compact') setMessage('Saved pack unavailable. Using bundled MiniLM.')
      if (result.reason === 'corrupt') setMessage('Saved pack failed verification. Remove it to install another copy.')
      if (result.reason === 'hardware') setMessage('Automatic kept MiniLM because hardware information is limited or below the trial threshold.')
      if (result.reason === 'temporary') setMessage('Could not save the pack. It is available for this visit only.')
      if (result.ms !== undefined) setMessage(`Local trial: ${result.ms} ms per request. Automatic uses compact at ${compactPack.trial.maxMs} ms or faster.`)
      if (source !== 'saved' && result.installed) {
        try { localStorage.setItem(preference, 'compact') } catch { /* Best effort. */ }
      }
      setModel(result.session ?? null)
    }
    void activate().catch(() => {
      if (!active()) return
      setMessage(source === 'remove' ? 'Could not remove the saved pack.'
        : source === 'download' ? 'Could not download or verify this controller’s pack. Using bundled MiniLM.'
        : 'Could not verify or load this pack. Using bundled MiniLM.')
    }).finally(() => { if (active()) setBusy(false) })
    return () => abort.abort()
    // Persistence is an explicit choice made at import, not a trigger to reload a model.
  }, [mode, source, attempt])

  function importPack(input: Blob | 'download') {
    setModel(null)
    setMode('compact')
    setSource(input)
    setAttempt(value => value + 1)
  }

  const controls = (
    <details className="mt-2 text-sm text-oz-muted">
      <summary className="cursor-pointer">Local preview model: {busy ? 'Checking…' : model ? compactPack.name : 'Bundled MiniLM'}</summary>
      <p className="my-2">GLiNER compact v1 · {(compactPack.bytes / 1e6).toFixed(1)} MB · {compactPack.license}. Experimental preview for one named computer and one operation. Allow at least 800 MiB free memory.</p>
      <fieldset disabled={busy} className="flex flex-wrap items-center gap-3 disabled:opacity-60">
        <label>Provider{' '}
          <select className="bg-oz-bg p-1" value={!busy && !model && mode === 'compact' ? 'mini' : mode} onChange={e => { choose(e.target.value as Mode); setAttempt(value => value + 1) }}>
            <option value="auto">Automatic</option>
            <option value="mini">Bundled MiniLM</option>
            <option value="compact" disabled={!installed && !model}>GLiNER compact</option>
          </select>
        </label>
        {installed && <button type="button" onClick={() => { setModel(null); setSource('remove'); setAttempt(value => value + 1) }}>Remove saved pack</button>}
        {!model && !installed && window.crypto?.subtle && <>
          <label><input type="checkbox" checked={remember} onChange={e => setRemember(e.target.checked)} /> Save in this browser</label>
          <input aria-label="Load GLiNER compact ZIP" type="file" accept=".zip" onChange={event => {
            const file = event.target.files?.[0]
            if (file) importPack(file)
            event.target.value = ''
          }} />
          <button type="button" className="text-oz-primary" onClick={() => importPack('download')}>Download from controller</button>
        </>}
      </fieldset>
      <p className="mt-2" role="status">{!window.crypto?.subtle ? 'Pack verification requires HTTPS or localhost.' : message || (installed ? 'Pack saved in this browser.' : model ? 'This visit only.' : 'Automatic only considers saved packs.')}</p>
    </details>
  )
  return { model, controls, fallback: () => choose('mini') }
}
