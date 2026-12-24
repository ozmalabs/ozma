import {
  listAudioDestinations,
  type AudioDestination,
} from './playbackOwner'

export interface MediaDevicesLike {
  enumerateDevices?: () => Promise<MediaDeviceInfo[]>
  addEventListener?: (
    type: string,
    listener: EventListenerOrEventListenerObject,
    options?: AddEventListenerOptions | boolean,
  ) => void
  removeEventListener?: (
    type: string,
    listener: EventListenerOrEventListenerObject,
    options?: EventListenerOptions | boolean,
  ) => void
}

export interface SinkableVideoLike {
  sinkId?: string | { deviceId?: string } | null
  addEventListener?: HTMLMediaElement['addEventListener']
  removeEventListener?: HTMLMediaElement['removeEventListener']
}

export interface ActiveAudioOutputBinding {
  destinationId: string
  sessionId?: string | null
  generation?: number | null
}

export interface AudioOutputLossInput {
  destinationId: string | null
  destinations: AudioDestination[] | null
  sinkId: unknown
}

export interface AudioOutputMonitorOptions {
  mediaDevices?: MediaDevicesLike | null
  video?: SinkableVideoLike | null
  listDestinations?: () => Promise<AudioDestination[]>
  /** Identifies the exact active binding generation/session plus output. */
  getActiveBinding: () => ActiveAudioOutputBinding | null
  onDestinations: (destinations: AudioDestination[]) => void
  onDestinationsError?: () => void
  onOutputLost: (reason: string) => void | Promise<void>
}

export interface AudioOutputMonitor {
  start(): void
  refresh(): Promise<AudioDestination[]>
  check(trigger: 'devicechange' | 'sinkchange'): boolean
  dispose(): void
}

interface RefreshResult {
  destinations: AudioDestination[]
  applied: boolean
}

/** Normalize both the legacy string sinkId and the newer `{ deviceId }` shape. */
export function readSinkId(video: SinkableVideoLike | null | undefined): string | undefined {
  if (!video || !('sinkId' in video)) return undefined
  const value = video.sinkId
  if (typeof value === 'string') return value
  if (value && typeof value === 'object' && typeof value.deviceId === 'string') {
    return value.deviceId
  }
  return undefined
}

export function expectedSinkId(destinationId: string): string {
  return destinationId === 'default' ? '' : destinationId
}

/**
 * Return an explicit loss reason when the active selected audio output is gone
 * or the media element silently moved to a different sink.  System default is
 * an alias owned by the browser and is only checked when it has an explicit
 * non-default identity; explicit device selections never silently fall back.
 */
export function audioOutputLossReason(input: AudioOutputLossInput): string | null {
  const destinationId = input.destinationId
  if (!destinationId || destinationId === 'default') return null
  if (
    input.destinations !== null
    && !input.destinations.some(destination => destination.id === destinationId)
  ) {
    return `selected audio output "${destinationId}" is no longer available`
  }
  if (input.sinkId !== undefined) {
    const actual = typeof input.sinkId === 'string'
      ? input.sinkId
      : (
          input.sinkId && typeof input.sinkId === 'object'
          && 'deviceId' in input.sinkId
          && typeof (input.sinkId as { deviceId?: unknown }).deviceId === 'string'
            ? (input.sinkId as { deviceId: string }).deviceId
            : undefined
        )
    if (actual !== undefined && actual !== expectedSinkId(destinationId)) {
      const shown = actual === 'default' ? 'system default' : actual || 'system default'
      return `selected audio output "${destinationId}" changed to "${shown}"`
    }
  }
  return null
}

export function createAudioOutputMonitor(options: AudioOutputMonitorOptions): AudioOutputMonitor {
  const listDestinations = options.listDestinations ?? listAudioDestinations
  const mediaDevices = options.mediaDevices ?? null
  const video = options.video ?? null
  let disposed = false
  let refreshSequence = 0
  let destinations: AudioDestination[] | null = null
  let reportedLossKey: string | null = null
  let lastActiveBindingKey: string | null = null
  let started = false

  const activeBinding = (): ActiveAudioOutputBinding | null => options.getActiveBinding()

  const bindingKey = (binding: ActiveAudioOutputBinding): string => JSON.stringify([
    binding.sessionId ?? null,
    binding.generation ?? null,
    binding.destinationId,
  ])

  const currentBindingKey = (): string | null => {
    const binding = activeBinding()
    return binding ? bindingKey(binding) : null
  }

  const performRefresh = async (): Promise<RefreshResult> => {
    const requestId = ++refreshSequence
    try {
      const next = await listDestinations()
      if (disposed || requestId !== refreshSequence) {
        // A stale enumeration result must not overwrite or drive checks for a
        // newer refresh sequence.
        return { destinations: destinations ?? [], applied: false }
      }
      destinations = next
      options.onDestinations(next)
      return { destinations: next, applied: true }
    } catch {
      if (!disposed && requestId === refreshSequence) {
        // Enumeration failure is unknown, not proof that a device vanished.
        destinations = null
        options.onDestinationsError?.()
        return { destinations: [], applied: true }
      }
      return { destinations: destinations ?? [], applied: false }
    }
  }

  const refresh = async (): Promise<AudioDestination[]> => (
    await performRefresh()
  ).destinations

  const check = (_trigger: 'devicechange' | 'sinkchange'): boolean => {
    if (disposed) return false
    const binding = activeBinding()
    if (!binding || !binding.destinationId) {
      lastActiveBindingKey = null
      reportedLossKey = null
      return false
    }
    const key = bindingKey(binding)
    if (lastActiveBindingKey !== key) {
      lastActiveBindingKey = key
      reportedLossKey = null
    }
    const reason = audioOutputLossReason({
      destinationId: binding.destinationId,
      destinations,
      sinkId: readSinkId(video),
    })
    if (!reason) return false
    if (reportedLossKey === key) return true
    reportedLossKey = key
    void options.onOutputLost(reason)
    return true
  }

  const refreshAndCheck = (): void => {
    if (disposed) return
    const bindingAtStart = currentBindingKey()
    void performRefresh().then(result => {
      if (disposed || !result.applied) return
      // A refresh/event that began for another binding (or no binding) must
      // not report loss against a replacement binding.
      if (currentBindingKey() !== bindingAtStart) return
      check('devicechange')
    })
  }

  let onDeviceChange: (() => void) | null = null
  let onSinkChange: (() => void) | null = null

  return {
    start() {
      if (started || disposed) return
      started = true
      if (mediaDevices && typeof mediaDevices.addEventListener === 'function') {
        onDeviceChange = () => {
          if (!disposed) refreshAndCheck()
        }
        mediaDevices.addEventListener('devicechange', onDeviceChange)
      }
      if (video && typeof video.addEventListener === 'function') {
        onSinkChange = () => {
          if (!disposed) check('sinkchange')
        }
        video.addEventListener('sinkchange', onSinkChange)
      }
      refreshAndCheck()
    },
    refresh,
    check,
    dispose() {
      if (disposed) return
      disposed = true
      refreshSequence += 1
      if (mediaDevices && onDeviceChange && typeof mediaDevices.removeEventListener === 'function') {
        mediaDevices.removeEventListener('devicechange', onDeviceChange)
      }
      if (video && onSinkChange && typeof video.removeEventListener === 'function') {
        video.removeEventListener('sinkchange', onSinkChange)
      }
      onDeviceChange = null
      onSinkChange = null
    },
  }
}
