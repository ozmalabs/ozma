// Presentation only. A temporary wait is not an owner transition or a new play request.
export function observeHlsBuffering(video: HTMLVideoElement, update: (waiting: boolean) => void) {
  const controller = new AbortController()
  const { signal } = controller
  const waiting = () => update(!video.paused && !video.ended && !video.error && video.readyState < video.HAVE_FUTURE_DATA)
  const clear = () => update(false)
  video.addEventListener('waiting', waiting, { signal })
  for (const name of ['playing', 'pause', 'ended', 'error', 'emptied']) {
    video.addEventListener(name, clear, { signal })
  }
  return () => controller.abort()
}
