import { useEffect, useRef, useState } from 'react'

type BrowserClient = {
  set_listener(listener: (event: { type: string; detail?: string }) => void): void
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
  const failure = useRef(onFailure)
  failure.current = onFailure
  const inputEnabled = useRef(control)
  inputEnabled.current = control
  const picture = useRef(onPicture)
  picture.current = onPicture
  const [status, setStatus] = useState('Connecting to the selected target…')

  useEffect(() => {
    const canvas = canvasRef.current!
    const listeners = new AbortController()
    const { signal } = listeners
    let client: BrowserClient | undefined
    let statsTimer: number | undefined
    const deadline = window.setTimeout(() => fail('No picture arrived from the target.'), 10000)

    function fail(reason: string) {
      if (signal.aborted) return
      setStatus(reason)
      picture.current?.(false)
      listeners.abort()
      window.clearTimeout(deadline)
      window.clearInterval(statsTimer)
      client?.close()
      failure.current(reason)
    }

    function closed(reason: string) {
      if (signal.aborted) return
      setStatus(reason)
      picture.current?.(false)
      listeners.abort()
      window.clearTimeout(deadline)
      window.clearInterval(statsTimer)
    }

    async function connect() {
      try {
        const url = '/ui/setup-client/ozma_web.js'
        const module: BrowserModule = await import(/* @vite-ignore */ url)
        await module.default()
        if (signal.aborted) return
        client = await module.OzmaClient.connect(canvas, JSON.stringify(offer), certificate)
        if (signal.aborted) {
          client.close()
          return
        }
        const connected = client
        connected.set_listener(event => {
          // The target can revoke focus between a status refresh and a key
          // event. That rejection does not invalidate the picture connection.
          if (event.type === 'error' && event.detail === 'The connection does not own target input') return
          if (event.type === 'error') fail(event.detail || 'The target connection failed.')
          if (event.type === 'closed') closed(event.detail || 'The target connection ended. Refresh session status to see the reason.')
        })
        statsTimer = window.setInterval(() => {
          if (connected.stats().videoFrames > 0) {
            picture.current?.(true)
            setStatus('Picture drawn on this canvas. Target input effects are unverified.')
            window.clearTimeout(deadline)
            window.clearInterval(statsTimer)
          }
        }, 200)
        const send = (action: () => void) => {
          if (!inputEnabled.current) return
          try { action() } catch { fail('Could not send input to the selected target.') }
        }
        const release = () => send(() => connected.release_all())
        const pointer = (event: PointerEvent) => {
          const bounds = canvas.getBoundingClientRect()
          const position = (offset: number, length: number, pixels: number) =>
            Math.max(0, Math.min(pixels - 1, Math.round(offset / length * pixels)))
          connected.send_pointer(position(event.clientX - bounds.left, bounds.width, canvas.width),
            position(event.clientY - bounds.top, bounds.height, canvas.height))
        }
        const key = (event: KeyboardEvent) => {
          if (!inputEnabled.current) return
          const usage = module.jsCodeToHid(event.code)
          if (usage == null) return
          event.preventDefault()
          const flags = Number(event.ctrlKey) | (Number(event.shiftKey) << 1) |
            (Number(event.altKey) << 2) | (Number(event.metaKey) << 3)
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
          send(() => { pointer(event); connected.send_button(event.button, true) })
        }, { signal })
        canvas.addEventListener('pointerup', event => send(() => connected.send_button(event.button, false)), { signal })
        canvas.addEventListener('pointercancel', release, { signal })
        canvas.addEventListener('blur', release, { signal })
        window.addEventListener('blur', release, { signal })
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
    return () => {
      listeners.abort()
      window.clearTimeout(deadline)
      window.clearInterval(statsTimer)
      if (inputEnabled.current) {
        try { client?.release_all() } catch { /* Node releases on disconnect. */ }
      }
      client?.close()
    }
  }, [offer, certificate])

  return <div className="mt-4 space-y-2">
    <p role="status" className="text-sm text-oz-muted">{status}</p>
    <canvas ref={canvasRef} tabIndex={control ? 0 : undefined} aria-label={label} className="w-full bg-black" />
  </div>
}
