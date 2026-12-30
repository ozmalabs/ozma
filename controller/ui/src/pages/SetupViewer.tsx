import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react'

type ClientEvent = { type: string; detail?: string }

// ozma-web currently sends Rust Debug strings for SessionState and SessionEvent.
function ended({ type, detail = '' }: ClientEvent) {
  if (type === 'closed' || type === 'bye') return true
  if (type === 'session') return /^(Ended|Rejected|TimedOut|Failed)$/.test(detail)
  return type === 'event' && (/^Ended \{/.test(detail) ||
    /^StateChanged \{ .*state: (Ended|Rejected|TimedOut|Failed) \}$/.test(detail))
}

type BrowserClient = {
  set_listener(listener: (event: ClientEvent) => void): void
  status(): string
  last_error(): string | undefined
  stats(): { videoFrames: number }
  send_key(usage: number, down: boolean, modifiers: number): void
  send_pointer(x: number, y: number): void
  send_button(button: number, down: boolean): void
  send_wheel(x: number, y: number): void
  release_all(): void
  close(): void
}

type BrowserModule = {
  default(): Promise<unknown>
  OzmaClient: { connect(canvas: HTMLCanvasElement, offer: string, certificate: string): Promise<BrowserClient> }
  jsCodeToHid(code: string): number | null | undefined
}

export default function SetupViewer({ offer, certificate, control, label = 'Remote picture', onPicture, onFailure }: {
  offer: object
  certificate: string
  control: boolean
  label?: string
  onPicture?(ready: boolean): void
  onFailure(reason: string): void
}) {
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const hintId = useId()
  const hintRef = useRef<HTMLParagraphElement>(null)
  const f8Ref = useRef<HTMLButtonElement>(null)
  const failure = useRef(onFailure)
  failure.current = onFailure
  const inputEnabled = useRef(control)
  const releaseControl = useRef<(() => void) | null>(null)
  const sendF8 = useRef<(() => void) | null>(null)
  const heldActivation = useRef(new Set<string>())
  useLayoutEffect(() => {
    const lost = inputEnabled.current && !control
    inputEnabled.current = control
    if (lost) {
      // Cleanup of the old connection only. Never enable sending to do this.
      releaseControl.current?.()
      canvasRef.current?.blur()
    }
  }, [control])
  useEffect(() => {
    // Restrict default activation suppression to buttons in this viewer's
    // review section, and only repeats originating in the remote picture.
    const canvas = canvasRef.current!
    const section = canvas.closest('section') ?? canvas.closest('main') ?? canvas.parentElement!
    const held = heldActivation.current
    const local = (event: KeyboardEvent) => {
      if (event.target === canvas || !held.has(event.code)) return
      if (event.type === 'keyup' || !event.repeat) {
        held.delete(event.code)
      } else if (event.target instanceof HTMLButtonElement) {
        event.preventDefault()
      }
    }
    section.addEventListener('keydown', local, true)
    section.addEventListener('keyup', local, true)
    return () => {
      section.removeEventListener('keydown', local, true)
      section.removeEventListener('keyup', local, true)
    }
  }, [])
  const picture = useRef(onPicture)
  picture.current = onPicture
  const [status, setStatus] = useState('Connecting to the selected target…')

  useLayoutEffect(() => {
    const canvas = canvasRef.current!
    // WebCodecs may deliver output after close, even while another offer is
    // using the same visible canvas. Only this effect can publish those pixels.
    const decoded = document.createElement('canvas')
    const listeners = new AbortController()
    const { signal } = listeners
    let client: BrowserClient | undefined
    let animation: number | undefined
    setStatus('Connecting to the selected target…')
    const deadline = window.setTimeout(() => fail('No picture arrived from the target.'), 10000)

    function stop(reason?: string, failed = false) {
      if (signal.aborted) return
      listeners.abort()
      releaseControl.current = null
      sendF8.current = null
      window.clearTimeout(deadline)
      if (animation !== undefined) window.cancelAnimationFrame(animation)
      canvas.width = canvas.width // Reset the backing store, retaining its aspect ratio.
      decoded.width = 0
      if (reason) setStatus(reason)
      picture.current?.(false)
      if (!reason && inputEnabled.current) {
        try { client?.release_all() } catch { /* Node releases on disconnect. */ }
      }
      try { client?.close() } finally { if (failed && reason) failure.current(reason) }
    }

    function fail(reason: string) {
      stop(reason, true)
    }

    async function connect() {
      try {
        const url = '/ui/setup-client/ozma_web.js'
        const module: BrowserModule = await import(/* @vite-ignore */ url)
        await module.default()
        if (signal.aborted) return
        client = await module.OzmaClient.connect(decoded, JSON.stringify(offer), certificate)
        if (signal.aborted) {
          client.close()
          return
        }
        const connected = client
        const receive = (event: ClientEvent) => {
          if (signal.aborted) return
          // The target can revoke focus between a status refresh and a key
          // event. That rejection does not invalidate the picture connection.
          if (event.type === 'error' && event.detail === 'The connection does not own target input') return
          if (event.type === 'error') fail(event.detail || 'The target connection failed.')
          if (ended(event)) stop(event.type === 'closed' && event.detail || 'The target connection ended. Refresh session status to see the reason.')
        }
        connected.set_listener(receive)
        // set_listener does not replay a transport loss during connect().
        const type = connected.status()
        receive({ type, detail: type === 'error' ? connected.last_error() : undefined })
        if (signal.aborted) return
        const context = canvas.getContext('2d')
        if (!context) return fail('Could not display the target picture.')
        let presented = 0
        const present = () => {
          if (signal.aborted) return
          try {
            const frames = connected.stats().videoFrames
            if (frames > presented) {
              if (canvas.width !== decoded.width) canvas.width = decoded.width
              if (canvas.height !== decoded.height) canvas.height = decoded.height
              context.drawImage(decoded, 0, 0)
              if (!presented) {
                window.clearTimeout(deadline)
                setStatus('First picture drawn on this canvas.')
                picture.current?.(true)
              }
              presented = frames
            }
          } catch {
            return fail('Could not display the target picture.')
          }
          if (!signal.aborted) animation = window.requestAnimationFrame(present)
        }
        animation = window.requestAnimationFrame(present)
        const send = (action: () => void) => {
          if (!inputEnabled.current) return
          try { action() } catch { fail('Could not send input to the selected target.') }
        }
        const forwarded = new Set<string>()
        const buttons = new Set<number>()
        const clear = () => {
          forwarded.clear()
          buttons.clear()
          if (signal.aborted) return
          try { connected.release_all() } catch { fail('Could not release input on the selected target.') }
        }
        releaseControl.current = () => {
          if (forwarded.size || buttons.size) clear()
        }
        const release = () => { if (inputEnabled.current) clear() }
        sendF8.current = () => {
          if (signal.aborted) return
          const usage = module.jsCodeToHid('F8')
          if (usage != null) send(() => {
            connected.send_key(usage, true, 0)
            connected.send_key(usage, false, 0)
          })
        }
        const pointer = (event: PointerEvent) => {
          const bounds = canvas.getBoundingClientRect()
          const position = (offset: number, length: number, pixels: number) =>
            Math.max(0, Math.min(pixels - 1, Math.round(offset / length * pixels)))
          connected.send_pointer(position(event.clientX - bounds.left, bounds.width, canvas.width),
            position(event.clientY - bounds.top, bounds.height, canvas.height))
        }
        const key = (event: KeyboardEvent) => {
          if (!inputEnabled.current) return
          const exit = (event.code === 'F8' && !event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey) ||
            (event.code === 'Backslash' && event.ctrlKey && event.altKey && !event.metaKey && !event.shiftKey && !event.getModifierState('AltGraph'))
          if (event.type === 'keydown' && !event.repeat && exit) {
            event.preventDefault()
            // Moving focus triggers the same release as any other canvas blur.
            hintRef.current?.focus()
            return
          }
          const usage = module.jsCodeToHid(event.code)
          if (usage == null) return
          event.preventDefault()
          if (event.type === 'keyup') {
            heldActivation.current.delete(event.code)
            if (!forwarded.delete(event.code)) return
          } else if (event.repeat) {
            if (!forwarded.has(event.code)) return
          } else {
            forwarded.add(event.code)
            if (['Enter', 'NumpadEnter', 'Space'].includes(event.code)) heldActivation.current.add(event.code)
          }
          // Browser modifier flags may still reflect a key held across a
          // previous release. Only modifiers pressed in this focus count.
          const active = (name: string) => forwarded.has(`${name}Left`) || forwarded.has(`${name}Right`)
          const flags = Number(event.ctrlKey && active('Control')) | (Number(event.shiftKey && active('Shift')) << 1) |
            (Number(event.altKey && active('Alt')) << 2) | (Number(event.metaKey && active('Meta')) << 3)
          send(() => connected.send_key(usage, event.type === 'keydown', flags))
        }
        canvas.addEventListener('keydown', key, { signal })
        canvas.addEventListener('keyup', key, { signal })
        canvas.addEventListener('pointermove', event => send(() => pointer(event)), { signal })
        canvas.addEventListener('pointerdown', event => {
          if (!inputEnabled.current) return
          event.preventDefault()
          canvas.focus()
          canvas.setPointerCapture(event.pointerId)
          buttons.add(event.button)
          send(() => { pointer(event); connected.send_button(event.button, true) })
        }, { signal })
        canvas.addEventListener('pointerup', event => {
          if (buttons.delete(event.button)) send(() => connected.send_button(event.button, false))
        }, { signal })
        canvas.addEventListener('pointercancel', release, { signal })
        canvas.addEventListener('blur', () => {
          // Removing tabindex may synchronously blur before the layout
          // effect. With no held input there is nothing to release then.
          if (canvas.hasAttribute('tabindex') || forwarded.size || buttons.size) release()
        }, { signal })
        window.addEventListener('blur', release, { signal })
        // A tab can disappear without a blur event. Send while the transport
        // is still available; abrupt loss still needs node-side cleanup.
        window.addEventListener('pagehide', event => {
          release()
          // React may never unmount on tab destruction. A cached document
          // can return, so leave its session intact and release only input.
          if (!event.persisted) connected.close()
        }, { signal })
        document.addEventListener('visibilitychange', () => {
          if (document.visibilityState === 'hidden') release()
        }, { signal })
        canvas.addEventListener('contextmenu', event => { if (inputEnabled.current) event.preventDefault() }, { signal })
        canvas.addEventListener('wheel', event => {
          if (!inputEnabled.current) return
          event.preventDefault()
          const scale = event.deltaMode === 1 ? 40 : event.deltaMode === 2 ? 800 : 1
          send(() => connected.send_wheel(Math.round(event.deltaX * scale), Math.round(event.deltaY * scale)))
        }, { signal, passive: false })
      } catch (error) {
        const reason = typeof error === 'object' && error !== null && 'message' in error ? String(error.message) : String(error)
        fail(`Could not connect picture/input: ${reason}`)
      }
    }
    void connect()
    return () => stop()
  }, [offer, certificate])

  return <div className="mt-4 space-y-2">
    <p role="status" className="text-sm text-oz-muted">{status}</p>
    {control && <p ref={hintRef} id={hintId} tabIndex={-1} className="text-sm focus:outline focus:outline-2 focus:outline-offset-2"
      onKeyDown={event => {
        if (event.key === 'ArrowDown' && !event.repeat) {
          event.preventDefault()
          f8Ref.current?.focus()
        }
      }}>
      In the picture, Tab, Shift+Tab and Escape go to the remote computer. Press F8 or Ctrl+Alt+Backslash to return here. Then use Shift+Tab for session controls, Tab to return to the picture, or Down Arrow to reach Send F8.
    </p>}
    <canvas ref={canvasRef} tabIndex={control ? 0 : undefined} aria-label={label}
      aria-describedby={control ? hintId : undefined} aria-keyshortcuts={control ? 'F8 Control+Alt+\\' : undefined}
      className="w-full bg-black focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2" />
    {control && <button ref={f8Ref} type="button" className="rounded border px-3 py-2 text-sm"
      onKeyDown={event => { if (event.repeat && ['Enter', 'NumpadEnter', 'Space'].includes(event.code)) event.preventDefault() }}
      onClick={() => sendF8.current?.()}>Send F8 to remote computer</button>}
  </div>
}
