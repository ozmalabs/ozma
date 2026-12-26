import { useEffect, useLayoutEffect, useMemo, useRef, useState, type FormEvent } from 'react'
import { episodeLabels } from '../media/episodeLabels'
import type Hls from 'hls.js'
import { apiFetch } from '../api/client'
import { useAuth } from '../auth/AuthContext'
import { getToken } from '../auth/tokenStorage'
import ContinueWatching from '../components/ContinueWatching'
import ManagedKodiReceiver from '../components/ManagedKodiReceiver'
import {
  INTENT_STATE,
  INTENT_STATE_LABELS,
  loadMediaIntentCore,
  mediaIntentWasmUrl,
  type IntentOp,
} from '../media/intentCore'
import {
  BrowserPlaybackOwner,
  applyAudioDestination,
  getStablePlaybackOwnerId,
  listAudioDestinations,
  supportsAudioDestinationSelection,
  type AudioDestination,
  type PlaybackOwnerSnapshot,
} from '../media/playbackOwner'
import {
  createAudioOutputMonitor,
  type SinkableVideoLike,
} from '../media/audioOutputMonitor'
import { observeHlsBuffering } from '../media/hlsBuffering'
import { hlsFailureMessage } from '../media/hlsFailure'
import { supportsAvcFile, supportsHlsOutput } from '../media/receiverFormats'
import { validateDirectContentUrl, validateHlsSessionUrl } from '../media/playbackUrls'
import {
  isHlsJobAbortError,
  prepareHlsSession,
  type HlsSessionResponse,
} from '../media/hlsJob'
import { startDirectTicketRenewal } from '../media/directTicket'

interface CatalogItem {
  title: string
  media_type: string
  release_year?: number | null
  provider: string
  provider_item_id: string
  freshness: string
  media_identity?: { work_id: string; edition_id: string } | null
  source_revision?: string
  reviewed_identity?: {
    namespace: string; external_id: string; source_revision: string
    reviewed_by: string; reviewed_at: string
  } | null
  metadata?: Record<string, unknown>
  raw_reference?: Record<string, unknown>
  metadata_overrides?: Record<string, unknown>
}

interface MetadataEditorState {
  item: CatalogItem
  overview: string
  originalTitle: string
  officialRating: string
  genres: string
  tags: string
  communityRating: string
  identityNamespace: string
  identityExternalId: string
}

interface CatalogPageResponse { items: CatalogItem[]; next_cursor: string | null }

interface IdentityCandidateResponse {
  items: CatalogItem[]
  truncated: boolean
}

interface CatalogCollection {
  collection_id: string
  title: string
  source_revision: string
  member_count: number
  metadata: Record<string, unknown>
}

interface CollectionMembersResponse {
  collection: CatalogCollection & {
    member_provider_item_ids: string[]
    member_items: Array<Partial<CatalogItem> & { provider_item_id: string }>
    offset: number
    limit: number
  }
}

interface SeerrDiscoveryItem {
  work_id: string
  title: string
  release_year: number | null
  media_type: 'movie'
  availability: 'not_checked'
}

interface WatchlistEntry {
  entry_id: string
  work_id: string
  title: string
  media_type: string | null
}

interface SelectionResponse {
  offer: {
    offer_id: string; work_id: string; edition_id: string; provider_item_id: string
    video_codec: string; width: number; height: number
  }
  readiness: string
}

interface TrackProbeResponse {
  offer_id: string
  source_revision: string
  container: string | null
  video_codec: string | null
  video_codec_string: string | null
  audio_tracks: AudioTrackChoice[]
  subtitle_tracks: SubtitleTrackChoice[]
}

interface AudioTrackChoice {
  stream_index: number
  codec: string
  codec_string: string | null
  language: string | null
  channels: number
  channel_layout: string | null
  default: boolean
}

interface SubtitleTrackChoice {
  stream_index: number
  codec: string
  kind: string | null
  language: string | null
  role: string | null
  forced: boolean | null
  hearing_impaired: boolean | null
  hls_burn_in_supported: boolean
  hls_burn_in_reason: string | null
}

interface PlaybackProgress {
  position_ms: number
  duration_ms: number | null
  watched: boolean
}

interface ProgressBinding {
  token: string | null
  title: string
  workId: string
  editionId: string
  latest?: string
  scope?: string
  sample?: number
}

// The controller emits Python UTC isoformat(), with zero or six fractional
// digits. Validate the calendar and preserve microseconds when ordering rows.
function checkpointTime(value: unknown): string | null {
  if (typeof value !== 'string') return null
  const match = /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})(?:\.(\d{6}))?\+00:00$/.exec(value)
  if (!match || match[1].startsWith('0000')) return null
  const date = new Date(`${match[1]}Z`)
  if (!Number.isFinite(date.getTime()) || date.toISOString().slice(0, 19) !== match[1]) return null
  return `${match[1]}.${match[2] ?? '000000'}`
}

// The controller normalizes a checkpoint at or beyond 90% to watched.
// A successful HTTP status alone cannot confirm which checkpoint was saved.
function matchingReceipt(
  result: unknown, binding: ProgressBinding, positionMs: number, durationMs: number,
) {
  if (!result || typeof result !== 'object' || !('progress' in result)) return null
  const row = result.progress
  if (!row || typeof row !== 'object') return null
  const checkpoint = row as Record<string, unknown>
  const watched = positionMs >= durationMs * 0.9
  const time = checkpointTime(checkpoint.updated_at)
  const scope = checkpoint.principal_scope
  if (!time || typeof scope !== 'string' || !scope.trim() || (binding.scope && binding.scope !== scope)
    || positionMs > durationMs || checkpoint.work_id !== binding.workId
    || checkpoint.edition_id !== binding.editionId || checkpoint.duration_ms !== durationMs
    || checkpoint.watched !== watched || checkpoint.position_ms !== (watched ? durationMs : positionMs)) return null
  return { time, scope, watched }
}

const EMPTY_PLAYBACK_SNAPSHOT: PlaybackOwnerSnapshot = {
  state: 0,
  binding: null,
  pending: null,
  coreSource: 'wasm',
  leaseActive: false,
  leaseExpiresAt: null,
  serviceState: null,
}

function pendingOpLabel(op: IntentOp | null): string {
  switch (op) {
    case 3: return 'play'
    case 4: return 'pause'
    case 5: return 'seek'
    case 6: return 'stop'
    default: return ''
  }
}

function formatPlaybackTime(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return '0:00'
  const whole = Math.floor(seconds)
  return `${Math.floor(whole / 60)}:${String(whole % 60).padStart(2, '0')}`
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

function MigratedArtwork(props: {
  entityType: 'item' | 'collection'
  entityId: string
  alt: string
  className: string
}) {
  const [url, setUrl] = useState<string | null>(null)
  const containerRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    let cancelled = false
    let objectUrl: string | null = null
    let started = false
    let observer: IntersectionObserver | null = null
    const load = () => {
      if (started || cancelled) return
      started = true
      void apiFetch(
        `/api/v1/media/catalog/artwork/${props.entityType}/${encodeURIComponent(props.entityId)}/Primary/0`,
      ).then(async response => {
        if (!response.ok) return
        const blob = await response.blob()
        if (cancelled) return
        objectUrl = URL.createObjectURL(blob)
        setUrl(objectUrl)
      }).catch(() => {})
    }
    if (typeof IntersectionObserver === 'undefined' || !containerRef.current) {
      load()
    } else {
      observer = new IntersectionObserver(entries => {
        if (entries.some(entry => entry.isIntersecting)) {
          observer?.disconnect()
          load()
        }
      }, { rootMargin: '100px' })
      observer.observe(containerRef.current)
    }
    return () => {
      cancelled = true
      observer?.disconnect()
      if (objectUrl) URL.revokeObjectURL(objectUrl)
    }
  }, [props.entityId, props.entityType])

  return (
    <div ref={containerRef} className={url ? props.className : 'h-px'}>
      {url && <img src={url} alt={props.alt} className="h-full max-h-full w-full max-w-full rounded object-cover" />}
    </div>
  )
}

export default function MediaPage() {
  const { user } = useAuth()
  const [query, setQuery] = useState('')
  const [tmdbId, setTmdbId] = useState('')
  const [watchTitle, setWatchTitle] = useState('')
  const [items, setItems] = useState<CatalogItem[]>([])
  const labels = useMemo(() => episodeLabels(items), [items])
  // null before a successful page, empty string for Browse, otherwise the submitted prefix.
  const [catalogQuery, setCatalogQuery] = useState<string | null>(null)
  const [catalogCursor, setCatalogCursor] = useState<string | null>(null)
  const [catalogStale, setCatalogStale] = useState(false)
  const [seerrItems, setSeerrItems] = useState<SeerrDiscoveryItem[]>([])
  const [seerrMessage, setSeerrMessage] = useState('Search Seerr separately for movie works outside this catalog.')
  const [watchlist, setWatchlist] = useState<WatchlistEntry[]>([])
  const [collections, setCollections] = useState<CatalogCollection[]>([])
  const [selectedCollection, setSelectedCollection] = useState<CollectionMembersResponse['collection'] | null>(null)
  const [busy, setBusy] = useState(false)
  const [metadataEditor, setMetadataEditor] = useState<MetadataEditorState | null>(null)
  const [identityCandidates, setIdentityCandidates] = useState<IdentityCandidateResponse | null>(null)
  const [identityCandidateKey, setIdentityCandidateKey] = useState<string | null>(null)
  const [message, publishMessage] = useState('Search your indexed media catalog to find playable items.')
  // Even identical text can belong to a newer playback failure.
  const messageRevision = useRef(0)
  function setMessage(text: string) {
    const revision = ++messageRevision.current
    publishMessage(text)
    return () => messageRevision.current === revision
  }
  const [session, setSession] = useState<HlsSessionResponse | null>(null)
  const [directPlaybackOffer, setDirectPlaybackOffer] = useState<SelectionResponse['offer'] | null>(null)
  const [pendingOffer, setPendingOffer] = useState<SelectionResponse['offer'] | null>(null)
  const [pendingTitle, setPendingTitle] = useState('')
  const [directError, setDirectError] = useState('')
  const errorNotice = useRef<HTMLParagraphElement>(null)
  useEffect(() => {
    if (directError) errorNotice.current?.scrollIntoView({ block: 'center' })
  }, [directError])
  const selectionHeading = useRef<HTMLHeadingElement>(null)
  useEffect(() => {
    if (!pendingOffer) return
    selectionHeading.current?.focus({ preventScroll: true })
    selectionHeading.current?.scrollIntoView({ block: 'center' })
  }, [pendingOffer])
  const [kodiReceiverBound, setKodiReceiverBound] = useState(false)
  const [directPlaybackEligible, setDirectPlaybackEligible] = useState(false)
  const [directPlaybackMimeType, setDirectPlaybackMimeType] = useState('video/mp4')
  const [audioTracks, setAudioTracks] = useState<AudioTrackChoice[]>([])
  const [selectedAudioStreamIndex, setSelectedAudioStreamIndex] = useState<number | null>(null)
  const [subtitleTracks, setSubtitleTracks] = useState<SubtitleTrackChoice[]>([])
  const [selectedSubtitleStreamIndex, setSelectedSubtitleStreamIndex] = useState<number | null>(null)
  const [resumePositionMs, setResumePositionMs] = useState(0)
  const videoRef = useRef<HTMLVideoElement>(null)
  const revealPlayer = useRef(false)
  const catalogResults = useRef<HTMLUListElement>(null)
  const hasResults = items.length > 0
  useEffect(() => {
    if (!hasResults) return
    catalogResults.current?.focus({ preventScroll: true })
    catalogResults.current?.scrollIntoView({ block: 'start' })
  }, [hasResults])
  const hlsRef = useRef<Hls | null>(null)
  const hlsSessionIdRef = useRef<string | null>(null)
  const directOfferRef = useRef<SelectionResponse['offer'] | null>(null)
  const lastProgressWriteAtRef = useRef(0)
  const progressWrite = useRef<Promise<void> | null>(null)
  const progressBinding = useRef<ProgressBinding | null>(null)
  // Keep the existing 2xx duplicate suppression even if the receipt is unusable.
  const lastProgressResponse = useRef<{ key: string; receipt: ReturnType<typeof matchingReceipt> } | null>(null)
  const [saveNotice, setSaveNotice] = useState('')
  const [startWait, setStartWait] = useState<'save' | 'resume' | null>(null)
  const [cancelledOffer, setCancelledOffer] = useState<SelectionResponse['offer'] | null>(null)
  const cancelWaitingStart = useRef<(() => void) | null>(null)
  const [cancelledSaveWait, setCancelledSaveWait] = useState<Promise<void> | null>(null)
  const [pendingSave, setPendingSave] = useState<Promise<void> | null>(null)
  const [slowSave, setSlowSave] = useState<Promise<void> | null>(null)
  useEffect(() => {
    if (!pendingSave) return
    const timeout = window.setTimeout(() => {
      if (progressWrite.current !== pendingSave) return
      setSlowSave(pendingSave)
      cancelWaitingStart.current?.()
    }, 3000)
    return () => window.clearTimeout(timeout)
  }, [pendingSave])
  const completionRead = useRef<AbortController | null>(null)
  useEffect(() => {
    setSaveNotice('')
    setCancelledSaveWait(null)
    setPendingSave(null)
    setSlowSave(null)
    setStartWait(null)
    setCancelledOffer(null)
    return () => {
      cancelWaitingStart.current?.()
      completionRead.current?.abort()
      completionRead.current = null
    }
  }, [user?.id, user?.username])
  const ownerRef = useRef<BrowserPlaybackOwner | null>(null)
  const playbackStatusRef = useRef<HTMLDivElement>(null)
  const playbackStopButtonRef = useRef<HTMLButtonElement>(null)
  const stopReadyWaitersRef = useRef<Array<() => void>>([])
  const startInFlightRef = useRef(false)
  const [localStartPending, setLocalStartPending] = useState(false)
  const hlsJobAbortRef = useRef<AbortController | null>(null)
  const directTicketCleanupRef = useRef<(() => void) | null>(null)
  const leaseLostHandlerRef = useRef<(reason: string) => void>(() => {})
  const mediaFailureHandlerRef = useRef<(message: string) => void>(() => {})
  const outputLossHandlerRef = useRef<(reason: string) => void>(() => {})
  const outputLossHandlingRef = useRef(false)
  const [playbackSnapshot, setPlaybackSnapshot] = useState<PlaybackOwnerSnapshot>(EMPTY_PLAYBACK_SNAPSHOT)
  const [coreStatus, setCoreStatus] = useState<'loading' | 'ready' | 'error'>('loading')
  const [coreError, setCoreError] = useState<string | null>(null)
  const [coreLoadAttempt, setCoreLoadAttempt] = useState(0)
  const [destinations, setDestinations] = useState<AudioDestination[]>([])
  const [destinationSupported, setDestinationSupported] = useState(false)
  const [selectedDestinationId, setSelectedDestinationId] = useState('default')
  useLayoutEffect(() => {
    cancelWaitingStart.current?.()
  }, [pendingOffer, kodiReceiverBound, selectedDestinationId, selectedAudioStreamIndex, selectedSubtitleStreamIndex])
  const [waitingSession, setWaitingSession] = useState<HlsSessionResponse | null>(null)
  useLayoutEffect(() => {
    const video = videoRef.current
    setWaitingSession(null)
    if (!session || !video) return
    return observeHlsBuffering(video, waiting => setWaitingSession(waiting ? session : null))
  }, [session])
  const [playbackPosition, setPlaybackPosition] = useState(0)
  const [playbackDuration, setPlaybackDuration] = useState(0)
  const [seekPosition, setSeekPosition] = useState<number | null>(null)

  function clearDirectTicketRenewal() {
    const cleanup = directTicketCleanupRef.current
    directTicketCleanupRef.current = null
    if (!cleanup) return
    try { cleanup() } catch { /* Cleanup must remain idempotent and safe. */ }
  }

  useEffect(() => () => {
    progressBinding.current = null
    clearDirectTicketRenewal()
    hlsJobAbortRef.current?.abort()
    hlsJobAbortRef.current = null
    hlsRef.current?.destroy()
    hlsRef.current = null
    const sessionId = hlsSessionIdRef.current
    hlsSessionIdRef.current = null
    if (sessionId) void closeHlsSession(sessionId).catch(() => {})
  }, [])

  function isPlaybackStopReachable(): boolean {
    const button = playbackStopButtonRef.current
    const video = videoRef.current
    if (!button || !button.isConnected) return false
    if (!video || !video.isConnected) return false
    if (button.ownerDocument !== video.ownerDocument) return false
    if (button.disabled || button.getAttribute('aria-disabled') === 'true') return false
    if (button.hidden || button.getAttribute('aria-hidden') === 'true') return false
    try {
      const style = window.getComputedStyle(button)
      if (style.display === 'none' || style.visibility === 'hidden') return false
    } catch {
      // Computed style may be unavailable in non-browser test hosts.
    }
    return true
  }

  function waitForStopReachable(timeoutMs = 2_000): Promise<boolean> {
    if (isPlaybackStopReachable()) return Promise.resolve(true)
    return new Promise<boolean>(resolve => {
      let settled = false
      let timer: number | undefined
      const waiter = () => finish(true)
      const finish = (reachable: boolean) => {
        if (settled) return
        settled = true
        if (timer !== undefined) window.clearTimeout(timer)
        stopReadyWaitersRef.current = stopReadyWaitersRef.current.filter(entry => entry !== waiter)
        resolve(reachable)
      }
      stopReadyWaitersRef.current.push(waiter)
      timer = window.setTimeout(() => finish(false), timeoutMs)
    })
  }

  useEffect(() => {
    if (stopReadyWaitersRef.current.length === 0 || !isPlaybackStopReachable()) return
    const waiters = stopReadyWaitersRef.current
    stopReadyWaitersRef.current = []
    for (const resolve of waiters) resolve()
  })

  useEffect(() => {
    if (!directTicketCleanupRef.current) return
    if (!playbackSnapshot.leaseActive || !playbackSnapshot.binding) {
      clearDirectTicketRenewal()
    }
  }, [
    playbackSnapshot.leaseActive,
    playbackSnapshot.binding?.sessionId,
    playbackSnapshot.binding?.generation,
    playbackSnapshot.binding?.offerId,
  ])

  useEffect(() => {
    let cancelled = false
    let owner: BrowserPlaybackOwner | null = null
    setCoreStatus('loading')
    setCoreError(null)
    setPlaybackSnapshot(EMPTY_PLAYBACK_SNAPSHOT)
    const load = async () => {
      try {
        const core = await loadMediaIntentCore()
        if (cancelled) return
        owner = new BrowserPlaybackOwner({
          core,
          coreSource: 'wasm',
          ownerId: getStablePlaybackOwnerId(),
          fetchImpl: apiFetch,
          onStateChange: snapshot => {
            if (!cancelled) setPlaybackSnapshot(snapshot)
          },
          onLeaseLost: reason => {
            if (!cancelled) leaseLostHandlerRef.current(reason)
          },
          onMediaError: failureMessage => {
            if (!cancelled) mediaFailureHandlerRef.current(failureMessage)
          },
          statusAvailable: () => {
            const status = playbackStatusRef.current
            const video = videoRef.current
            if (!status || !status.isConnected || !video || !video.isConnected) return false
            if (status.ownerDocument !== video.ownerDocument) return false
            if (status.getAttribute('role') !== 'status') return false
            const live = status.getAttribute('aria-live')
            if (live !== 'polite' && live !== 'assertive') return false
            const html = status as HTMLElement
            if (html.hidden || html.getAttribute('aria-hidden') === 'true') return false
            try {
              const style = window.getComputedStyle(html)
              if (style.display === 'none' || style.visibility === 'hidden') return false
            } catch {
              // Computed style may be unavailable in non-browser test hosts.
            }
            return true
          },
          stopReachable: () => isPlaybackStopReachable(),
        })
        ownerRef.current = owner
        setCoreStatus('ready')
        setPlaybackSnapshot(owner.getSnapshot())
        if (coreLoadAttempt > 0) setMessage('Playback WASM core loaded; playback is available.')
      } catch (error) {
        if (cancelled) return
        console.error('media-intent WASM failed to load.', error)
        ownerRef.current = null
        setPlaybackSnapshot(EMPTY_PLAYBACK_SNAPSHOT)
        const reason = error instanceof Error ? error.message : 'unknown error'
        const guidance = `Playback is unavailable: ${mediaIntentWasmUrl()} could not be loaded (${reason}). Browsing works normally. Check that the deployed controller UI includes /ui/media-intent.wasm, then press Retry core or reload this page.`
        setCoreStatus('error')
        setCoreError(guidance)
        setMessage(guidance)
      }
    }
    void load()
    return () => {
      cancelled = true
      owner?.dispose()
      if (ownerRef.current === owner) ownerRef.current = null
    }
  }, [coreLoadAttempt])

  useEffect(() => {
    const supported = supportsAudioDestinationSelection()
    setDestinationSupported(supported)
    const mediaDevices = typeof navigator !== 'undefined' ? navigator.mediaDevices ?? null : null
    // The <video ref={videoRef}> element is rendered unconditionally, so its
    // ref is mounted before this passive effect attaches the sinkchange listener.
    const video = videoRef.current as SinkableVideoLike | null
    const monitor = createAudioOutputMonitor({
      mediaDevices,
      video,
      listDestinations: listAudioDestinations,
      getActiveBinding: () => {
        const owner = ownerRef.current
        if (!supported || !owner || !owner.hasActiveLease()) return null
        const binding = owner.getSnapshot().binding
        return binding
          ? {
              destinationId: binding.destinationId,
              generation: binding.generation,
              sessionId: binding.sessionId,
            }
          : null
      },
      onDestinations: next => setDestinations(next),
      onDestinationsError: () => setDestinations([]),
      onOutputLost: reason => outputLossHandlerRef.current(reason),
    })
    if (supported) monitor.start()
    return () => monitor.dispose()
  }, [])

  useEffect(() => {
    void refreshWatchlist()
    void refreshCollections()
  }, [])

  async function refreshCollections() {
    try {
      const response = await apiFetch('/api/v1/media/catalog/collections?limit=1000')
      if (!response.ok) throw await responseError(response)
      const result = await response.json() as { collections: CatalogCollection[] }
      setCollections(result.collections)
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Could not load imported collections.')
    }
  }

  async function openCollection(collection: CatalogCollection) {
    setBusy(true)
    try {
      const response = await apiFetch(
        `/api/v1/media/catalog/collections/${encodeURIComponent(collection.collection_id)}/members?limit=100`,
      )
      if (!response.ok) throw await responseError(response)
      const result = await response.json() as CollectionMembersResponse
      setSelectedCollection(result.collection)
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Could not load collection members.')
    } finally {
      setBusy(false)
    }
  }

  async function loadMoreCollectionMembers() {
    if (!selectedCollection) return
    setBusy(true)
    try {
      const offset = selectedCollection.member_provider_item_ids.length
      const response = await apiFetch(
        `/api/v1/media/catalog/collections/${encodeURIComponent(selectedCollection.collection_id)}/members?offset=${offset}&limit=100`,
      )
      if (!response.ok) throw await responseError(response)
      const result = await response.json() as CollectionMembersResponse
      setSelectedCollection(current => current ? {
        ...result.collection,
        member_provider_item_ids: [...current.member_provider_item_ids, ...result.collection.member_provider_item_ids],
        member_items: [...current.member_items, ...result.collection.member_items],
      } : result.collection)
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Could not load more collection members.')
    } finally {
      setBusy(false)
    }
  }

  async function refreshWatchlist() {
    try {
      const response = await apiFetch('/api/v1/media/watchlist?limit=200')
      if (!response.ok) throw await responseError(response)
      const result = await response.json() as { entries: WatchlistEntry[] }
      setWatchlist(result.entries)
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Could not load your watchlist.')
    }
  }

  async function closeHlsSession(sessionId: string, keepalive = false): Promise<void> {
    const response = await apiFetch(
      `/api/v1/media/hls/${encodeURIComponent(sessionId)}`,
      { method: 'DELETE', keepalive },
    )
    if (!response.ok) throw await responseError(response)
  }

  async function stopCurrentPlayback(
    options: {
      keepSelection?: boolean
      keepalive?: boolean
      releaseReason?: 'closed' | 'lost'
    } = {},
  ): Promise<boolean> {
    clearDirectTicketRenewal()
    const previousHlsSessionId = hlsSessionIdRef.current ?? session?.session_id ?? null
    const finalSave = saveProgress(true, options.keepalive === true)
    const owner = ownerRef.current
    const leaseClose = owner
      ? owner.closeActive(options.releaseReason ?? 'closed', { keepalive: options.keepalive === true })
      : Promise.resolve()
    const activeHls = hlsRef.current
    hlsRef.current = null
    activeHls?.destroy()
    directOfferRef.current = null
    setSession(null)
    if (!options.keepSelection) setPendingOffer(null)
    if (!options.keepSelection) {
      setDirectError('')
      setDirectPlaybackEligible(false)
      setDirectPlaybackMimeType('video/mp4')
    }
    setDirectPlaybackOffer(null)
    if (videoRef.current) {
      videoRef.current.pause()
      videoRef.current.removeAttribute('src')
      videoRef.current.load()
    }
    setPlaybackPosition(0)
    setPlaybackDuration(0)
    setSeekPosition(null)
    if (hlsSessionIdRef.current === previousHlsSessionId) hlsSessionIdRef.current = null
    let cleanupOk = true
    if (previousHlsSessionId) {
      try {
        // The progress endpoint still needs the session for a queued final save.
        await finalSave
        await closeHlsSession(previousHlsSessionId, options.keepalive === true)
      } catch {
        cleanupOk = false
      }
    }
    await leaseClose
    return cleanupOk
  }

  async function saveWatch(workId: string, title: string, mediaType: string): Promise<boolean> {
    setBusy(true)
    try {
      const response = await apiFetch('/api/v1/media/watchlist', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ work_id: workId, title, media_type: mediaType }),
      })
      if (!response.ok) throw await responseError(response)
      const result = await response.json() as { entry: WatchlistEntry; created: boolean }
      setWatchlist(current => [
        result.entry, ...current.filter(entry => entry.work_id !== result.entry.work_id),
      ].slice(0, 200))
      setMessage(result.created ? `Saved ${title} to your watchlist.` : `${title} is already in your watchlist.`)
      return true
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Could not save this work.')
      return false
    } finally {
      setBusy(false)
    }
  }

  async function saveUnavailableMovie(event: FormEvent) {
    event.preventDefault()
    const id = tmdbId.trim()
    const title = watchTitle.trim()
    if (!/^[1-9][0-9]{0,11}$/.test(id) || !title) {
      setMessage('Enter a positive TMDB movie ID and title to save an unavailable work.')
      return
    }
    if (await saveWatch(`movie:tmdb:${id}`, title, 'movie')) {
      setTmdbId('')
      setWatchTitle('')
    }
  }

  async function removeWatch(entry: WatchlistEntry) {
    setBusy(true)
    try {
      const response = await apiFetch(
        `/api/v1/media/watchlist?entry_id=${encodeURIComponent(entry.entry_id)}`,
        { method: 'DELETE' },
      )
      if (!response.ok) throw await responseError(response)
      setWatchlist(current => current.filter(row => row.entry_id !== entry.entry_id))
      setMessage(`Removed ${entry.title} from your watchlist.`)
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Could not remove this work.')
    } finally {
      setBusy(false)
    }
  }

  async function searchSeerr() {
    const normalized = query.trim()
    if (!normalized) return
    setBusy(true)
    setSeerrMessage('Searching Seerr…')
    setSeerrItems([])
    try {
      const response = await apiFetch(`/api/v1/media/discovery/seerr?q=${encodeURIComponent(normalized)}`)
      if (!response.ok) throw await responseError(response)
      const result = await response.json() as { items: SeerrDiscoveryItem[] }
      setSeerrItems(result.items)
      setSeerrMessage(result.items.length
        ? `${result.items.length} exact Seerr movie match(es); availability has not been checked.`
        : 'No exact movie match in Seerr.')
    } catch (error) {
      setSeerrMessage(error instanceof Error ? error.message : 'Seerr discovery failed.')
    } finally {
      setBusy(false)
    }
  }

  useEffect(() => {
    if (!session && !directPlaybackOffer && !playbackSnapshot.binding) return
    const saveBeforeHide = () => { void saveProgress(true, true) }
    const handleVisibility = () => {
      if (document.visibilityState === 'hidden') saveBeforeHide()
    }
    const handlePageHide = () => {
      saveBeforeHide()
      void stopCurrentPlayback({ keepSelection: true, keepalive: true })
    }
    document.addEventListener('visibilitychange', handleVisibility)
    window.addEventListener('pagehide', handlePageHide)
    return () => {
      document.removeEventListener('visibilitychange', handleVisibility)
      window.removeEventListener('pagehide', handlePageHide)
    }
  }, [session, directPlaybackOffer, playbackSnapshot.binding?.sessionId, playbackSnapshot.binding?.generation])

  function resetCatalog() {
    setItems([])
    setCatalogQuery(null)
    setCatalogCursor(null)
    setCatalogStale(false)
  }

  function search(event: FormEvent) {
    event.preventDefault()
    const normalized = query.trim()
    if (normalized) void searchCatalog(normalized)
  }

  async function searchCatalog(normalized: string) {
    if (busy) return
    setBusy(true)
    resetCatalog()
    setMessage('Searching the scoped catalog…')
    try {
      const priorPlaybackCleaned = await stopCurrentPlayback()
      setResumePositionMs(0)
      setSeerrItems([])
      setSeerrMessage('Search Seerr separately for movie works outside this catalog.')
      const response = await apiFetch(`/api/v1/media/catalog/search?q=${encodeURIComponent(normalized)}&limit=50`)
      if (!response.ok) throw await responseError(response)
      const result = await response.json() as CatalogPageResponse
      setItems(result.items)
      setCatalogQuery(normalized)
      setCatalogCursor(result.next_cursor)
      setMessage(
        (result.items.length ? `${result.items.length} catalog item(s).` : 'No matching catalog items.')
        + (priorPlaybackCleaned ? '' : ' Previous playback storage will expire automatically.'),
      )
    } catch (error) {
      const detail = error instanceof Error ? ` (${error.message})` : ''
      setMessage(`Catalog search failed${detail}. Try Search catalog again.`)
    } finally {
      setBusy(false)
    }
  }

  async function browseCatalog() {
    if (busy) return
    setBusy(true)
    resetCatalog()
    setMessage('Browsing the scoped catalog…')
    try {
      const priorPlaybackCleaned = await stopCurrentPlayback()
      setResumePositionMs(0)
      const response = await apiFetch('/api/v1/media/catalog/browse?limit=50')
      if (!response.ok) throw await responseError(response)
      const result = await response.json() as CatalogPageResponse
      setItems(result.items)
      setCatalogQuery('')
      setCatalogCursor(result.next_cursor)
      setMessage(result.items.length ? `${result.items.length} catalog item(s).` : 'No catalog items.')
      if (!priorPlaybackCleaned) setMessage('Previous playback storage will expire automatically.')
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Catalog browse failed.')
    } finally {
      setBusy(false)
    }
  }

  async function loadNextCatalogPage() {
    if (busy || catalogQuery === null) return
    if (catalogStale) {
      if (catalogQuery) await searchCatalog(catalogQuery)
      else await browseCatalog()
      return
    }
    if (!catalogCursor) return
    setBusy(true)
    setMessage('Loading more catalog items…')
    try {
      const path = catalogQuery ? `search?q=${encodeURIComponent(catalogQuery)}&` : 'browse?'
      const response = await apiFetch(`/api/v1/media/catalog/${path}limit=50&cursor=${encodeURIComponent(catalogCursor)}`)
      if (response.status === 409) {
        setCatalogCursor(null)
        setCatalogStale(true)
        setMessage('Catalog changed. Restart from the first page to refresh these results.')
        return
      }
      if (!response.ok) throw await responseError(response)
      const result = await response.json() as CatalogPageResponse
      setItems(current => [...current, ...result.items])
      setCatalogCursor(result.next_cursor)
      setMessage(result.items.length ? `${result.items.length} more catalog item(s).` : 'No more catalog items.')
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Could not load the next catalog page.')
    } finally {
      setBusy(false)
    }
  }

  function metadataText(value: unknown): string {
    if (typeof value === 'string') return value
    if (typeof value === 'number') return String(value)
    if (Array.isArray(value)) return value.filter((entry): entry is string => typeof entry === 'string').join('\n')
    return ''
  }

  function editorFromItem(item: CatalogItem): MetadataEditorState {
    const metadata = item.metadata ?? {}
    return {
      item,
      overview: metadataText(metadata.Overview),
      originalTitle: metadataText(metadata.OriginalTitle),
      officialRating: metadataText(metadata.OfficialRating),
      genres: metadataText(metadata.Genres),
      tags: metadataText(metadata.Tags),
      communityRating: metadataText(metadata.CommunityRating),
      identityNamespace: item.reviewed_identity?.namespace
        ?? (item.media_type === 'series' || item.media_type === 'episode' ? 'tvdb' : 'tmdb'),
      identityExternalId: item.reviewed_identity?.external_id ?? '',
    }
  }

  async function openMetadataEditor(item: CatalogItem) {
    setIdentityCandidates(null)
    setIdentityCandidateKey(null)
    setBusy(true)
    setMessage(`Loading provider facts for ${item.title}…`)
    try {
      const response = await apiFetch(
        `/api/v1/media/catalog/items/${encodeURIComponent(item.provider)}/${encodeURIComponent(item.provider_item_id)}`,
      )
      if (!response.ok) throw await responseError(response)
      const result = await response.json() as { item: CatalogItem }
      setMetadataEditor(editorFromItem(result.item))
      setMessage(`Provider facts loaded for ${item.title}. Local corrections are stored separately.`)
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Could not load catalog metadata.')
    } finally {
      setBusy(false)
    }
  }

  function metadataOverrides(editor: MetadataEditorState): Record<string, unknown> {
    const provider = editor.item.raw_reference ?? {}
    const overrides: Record<string, unknown> = {}
    const strings: Array<[string, string]> = [
      ['Overview', editor.overview],
      ['OriginalTitle', editor.originalTitle],
      ['OfficialRating', editor.officialRating],
    ]
    for (const [key, value] of strings) {
      if (value !== metadataText(provider[key])) overrides[key] = value
    }
    for (const [key, value] of [['Genres', editor.genres], ['Tags', editor.tags]] as const) {
      const entries = value.split(/\r?\n/).map(entry => entry.trim()).filter(Boolean)
      const providerEntries = Array.isArray(provider[key])
        ? (provider[key] as unknown[]).filter((entry): entry is string => typeof entry === 'string') : []
      if (JSON.stringify(entries) !== JSON.stringify(providerEntries)) overrides[key] = entries
    }
    const rating = editor.communityRating.trim()
    const providerRating = metadataText(provider.CommunityRating)
    if (rating && rating !== providerRating) overrides.CommunityRating = Number(rating)
    return overrides
  }

  async function saveMetadata(event: FormEvent) {
    event.preventDefault()
    if (!metadataEditor?.item.source_revision) {
      setMessage('This catalog item has no source revision and cannot be edited safely.')
      return
    }
    const editor = metadataEditor
    const overrides = metadataOverrides(editor)
    if (editor.communityRating.trim()) {
      const rating = Number(editor.communityRating)
      if (!Number.isFinite(rating) || rating < 0 || rating > 10) {
        setMessage('Community rating must be a number from 0 to 10.')
        return
      }
    }
    setBusy(true)
    setMessage(`Saving local metadata corrections for ${editor.item.title}…`)
    try {
      const response = await apiFetch(
        `/api/v1/media/catalog/items/${encodeURIComponent(editor.item.provider)}/${encodeURIComponent(editor.item.provider_item_id)}/metadata`,
        {
          method: 'PUT',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            expected_source_revision: editor.item.source_revision,
            overrides,
          }),
        },
      )
      if (response.status === 409) {
        const refreshed = await apiFetch(
          `/api/v1/media/catalog/items/${encodeURIComponent(editor.item.provider)}/${encodeURIComponent(editor.item.provider_item_id)}`,
        )
        if (refreshed.ok) {
          const result = await refreshed.json() as { item: CatalogItem }
          setMetadataEditor(editorFromItem(result.item))
        }
        setMessage('Provider metadata changed while you were editing. The latest values are loaded; review and save again.')
        return
      }
      if (!response.ok) throw await responseError(response)
      const result = await response.json() as { item: CatalogItem }
      setMetadataEditor(editorFromItem(result.item))
      setItems(current => current.map(row => (
        row.provider === result.item.provider && row.provider_item_id === result.item.provider_item_id
          ? { ...row, title: result.item.title, source_revision: result.item.source_revision,
            metadata: result.item.metadata, raw_reference: result.item.raw_reference,
            metadata_overrides: result.item.metadata_overrides }
          : row
      )))
      setMessage(`Saved viewer-scoped local corrections for ${result.item.title}. Provider facts remain unchanged.`)
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Could not save metadata corrections.')
    } finally {
      setBusy(false)
    }
  }

  async function saveReviewedIdentity() {
    if (!metadataEditor || metadataEditor.item.provider !== 'ozma-local'
        || !metadataEditor.item.source_revision || !metadataEditor.identityExternalId.trim()) {
      setMessage('Review requires a native item, its current source revision, and an external ID.')
      return
    }
    const editor = metadataEditor
    setBusy(true)
    setMessage(`Saving reviewed identity for ${editor.item.title}…`)
    try {
      const response = await apiFetch(
        `/api/v1/media/catalog/items/${encodeURIComponent(editor.item.provider)}/${encodeURIComponent(editor.item.provider_item_id)}/identity`,
        {
          method: 'PUT',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            expected_source_revision: editor.item.source_revision,
            namespace: editor.identityNamespace,
            external_id: editor.identityExternalId.trim(),
          }),
        },
      )
      if (!response.ok) throw await responseError(response)
      const result = await response.json() as { item: CatalogItem }
      setMetadataEditor(editorFromItem(result.item))
      setIdentityCandidates(null)
      setIdentityCandidateKey(null)
      setItems(current => current.map(row => (
        row.provider === result.item.provider && row.provider_item_id === result.item.provider_item_id
          ? { ...row, media_identity: result.item.media_identity,
            reviewed_identity: result.item.reviewed_identity }
          : row
      )))
      setMessage(
        `Reviewed ${result.item.reviewed_identity?.namespace}:${result.item.reviewed_identity?.external_id}; `
        + 'the file keeps its own edition identity and provider facts remain unchanged.',
      )
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Could not save the reviewed identity.')
    } finally {
      setBusy(false)
    }
  }

  async function checkIdentityCandidates() {
    if (!metadataEditor || metadataEditor.item.provider !== 'ozma-local'
        || !metadataEditor.identityExternalId.trim()) {
      setMessage('Enter a reviewed external ID before checking linked catalog items.')
      return
    }
    const editor = metadataEditor
    const key = `${editor.item.media_type}:${editor.identityNamespace}:${editor.identityExternalId.trim()}`
    setBusy(true)
    setMessage(`Checking catalog items linked to ${editor.identityNamespace}:${editor.identityExternalId.trim()}…`)
    try {
      const response = await apiFetch(
        `/api/v1/media/catalog/identity-candidates/${encodeURIComponent(editor.item.media_type)}`
        + `/${encodeURIComponent(editor.identityNamespace)}/${encodeURIComponent(editor.identityExternalId.trim())}`,
      )
      if (!response.ok) throw await responseError(response)
      const result = await response.json() as IdentityCandidateResponse
      setIdentityCandidates(result)
      setIdentityCandidateKey(key)
      setMessage(`Found ${result.items.length} fresh catalog item(s) with this exact work identity.`)
    } catch (error) {
      setIdentityCandidates(null)
      setIdentityCandidateKey(null)
      setMessage(error instanceof Error ? error.message : 'Could not check linked catalog items.')
    } finally {
      setBusy(false)
    }
  }

  function playbackCoreUnavailable(): string | null {
    if (coreStatus === 'ready' && ownerRef.current) return null
    if (coreStatus === 'error') {
      return coreError
        ?? 'Playback is unavailable because the media-intent WASM core could not be loaded. Press Retry core or reload this page.'
    }
    return 'The playback WASM core is still loading; try again in a moment.'
  }

  function retryPlaybackCore() {
    setMessage('Retrying playback WASM core load…')
    setCoreError(null)
    setCoreStatus('loading')
    setPlaybackSnapshot(EMPTY_PLAYBACK_SNAPSHOT)
    setCoreLoadAttempt(attempt => attempt + 1)
  }

  async function readResumePosition(offer: SelectionResponse['offer'], binding?: ProgressBinding, signal?: AbortSignal) {
    const response = await apiFetch(
      `/api/v1/media/progress?work_id=${encodeURIComponent(offer.work_id)}&edition_id=${encodeURIComponent(offer.edition_id)}&provider_item_id=${encodeURIComponent(offer.provider_item_id)}`,
      { cache: 'no-store', signal },
    )
    if (!response.ok) throw await responseError(response)
    const result = await response.json() as {
      progress: (PlaybackProgress & { updated_at: string; principal_scope: string }) | null
      provider_progress: PlaybackProgress | null
    }
    if (binding && result.progress) {
      binding.latest = checkpointTime(result.progress.updated_at) ?? undefined
      binding.scope = result.progress.principal_scope
    }
    const progress = result.progress ?? result.provider_progress
    return progress && !progress.watched ? progress.position_ms : 0
  }

  async function play(item: CatalogItem) {
    const unavailable = playbackCoreUnavailable()
    if (unavailable) {
      setMessage(unavailable)
      return
    }
    const workId = item.media_identity?.work_id
    const editionId = item.media_identity?.edition_id
    if (!workId || !editionId) {
      setMessage('This item has no stable external media identity, so the offer selector cannot safely match it yet.')
      return
    }
    setBusy(true)
    setMessage(`Selecting an authorized ready offer for ${item.title}…`)
    const priorPlaybackCleaned = await stopCurrentPlayback()
    try {
      const selectionResponse = await apiFetch(
        `/api/v1/media/offers/select?work_id=${encodeURIComponent(workId)}&edition_id=${encodeURIComponent(editionId)}`,
      )
      if (!selectionResponse.ok) throw await responseError(selectionResponse)
      const selection = await selectionResponse.json() as SelectionResponse
      const tracksResponse = await apiFetch(
        `/api/v1/media/offers/${encodeURIComponent(selection.offer.offer_id)}/tracks`,
      )
      if (!tracksResponse.ok) throw await responseError(tracksResponse)
      const trackResult = await tracksResponse.json() as TrackProbeResponse
      const choices = trackResult.audio_tracks
      const subtitleChoices = trackResult.subtitle_tracks
      const av1DirectProfile = trackResult.video_codec === 'av1'
        && trackResult.video_codec_string?.startsWith('av01.') === true
        && choices.every(track => track.codec === 'aac' && track.codec_string !== null)
      const directCodecParts = [
        ...(av1DirectProfile && trackResult.video_codec_string ? [trackResult.video_codec_string] : []),
        ...(av1DirectProfile ? choices.map(track => track.codec_string as string) : []),
      ]
      const directMimeType = av1DirectProfile && directCodecParts.length > 0
        ? `video/mp4; codecs="${directCodecParts.join(',')}"`
        : 'video/mp4'
      const probe = document.createElement('video')
      const supports = (type: string) => probe.canPlayType(type) !== ''
      const browserSupportsDirectMime = trackResult.video_codec === 'h264'
        ? supportsAvcFile(supports, choices[0]?.codec_string ?? null)
        : supports(directMimeType)
      const directEligible = (trackResult.container ?? '').split(',').some(value => value.trim() === 'mp4')
        && (trackResult.video_codec === 'h264' || av1DirectProfile)
        && choices.length <= 1 && choices.every(track => track.codec === 'aac')
        && subtitleChoices.length === 0
        && browserSupportsDirectMime
      setDirectPlaybackEligible(directEligible)
      setDirectPlaybackMimeType(directMimeType)
      const resumeMs = await readResumePosition(selection.offer)
      setPendingTitle(item.title)
      setPendingOffer(selection.offer)
      setResumePositionMs(resumeMs)
      setAudioTracks(choices)
      setSelectedAudioStreamIndex(choices.find(track => track.default)?.stream_index ?? choices[0]?.stream_index ?? null)
      setSubtitleTracks(subtitleChoices)
      setSelectedSubtitleStreamIndex(
        subtitleChoices.find(track => track.hls_burn_in_supported && track.forced)?.stream_index
        ?? subtitleChoices.find(track => track.hls_burn_in_supported && track.role === 'main')?.stream_index
        ?? null,
      )
      // Keep the resume estimate in the selection panel so a cancelled Start
      // can hide it without overwriting an unrelated status or failure.
      setMessage(
        `Ready to play ${item.title}; choose audio and optional subtitles.`
        + (priorPlaybackCleaned ? '' : ' The previous playback session will expire automatically.'),
      )
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Could not start playback.')
    } finally {
      setBusy(false)
    }
  }

  async function startPlayback(
    options: { destinationId?: string; startAtMs?: number } = {},
  ) {
    if (kodiReceiverBound) {
      setMessage('Managed Kodi receiver playback is active; stop the receiver session before starting local playback.')
      return
    }
    const unavailable = playbackCoreUnavailable()
    if (unavailable) {
      setMessage(unavailable)
      return
    }
    if (!pendingOffer) return
    const offer = pendingOffer
    const destinationId = options.destinationId ?? selectedDestinationId
    if (!destinationId.trim()) {
      setMessage('Select an audio output explicitly before starting playback.')
      return
    }
    if (startInFlightRef.current) return
    startInFlightRef.current = true
    setLocalStartPending(true)
    setCancelledOffer(null)
    setDirectError('')
    setBusy(true)
    let leaseOpened = false
    let createdHlsSessionId: string | null = null
    try {
      const video = videoRef.current
      const owner = ownerRef.current
      if (!video) throw new Error('Video element is unavailable.')
      if (!owner) throw new Error(playbackCoreUnavailable() ?? 'The playback owner is unavailable; retry loading the playback core.')
      const replacingPlayback = Boolean(session || directPlaybackOffer || owner.hasActiveLease())
      const startToken = getToken()
      const saveBinding: ProgressBinding = { token: startToken, title: pendingTitle, workId: offer.work_id, editionId: offer.edition_id }
      const stillCurrent = () => ownerRef.current === owner && getToken() === startToken
      let startPosition = resumePositionMs
      if (!replacingPlayback) {
        // An explicit start may follow a Stop whose final write is queued.
        const write = progressWrite.current
        if (write && (write === slowSave || write === cancelledSaveWait)) return
        // Cancel only this Start, including its fresh read. The save queue
        // and session teardown retain ownership of any outstanding write.
        const read = new AbortController()
        const cancelled = new Promise<null>(resolve => {
          cancelWaitingStart.current = () => {
            resolve(null)
            read.abort()
            setCancelledOffer(offer)
            if (write && progressWrite.current === write) setCancelledSaveWait(write)
          }
        })
        try {
          if (write) {
            setPendingSave(write)
            setStartWait('save')
            await Promise.race([write, cancelled])
            if (read.signal.aborted || progressWrite.current) return
          }
          if (!stillCurrent()) return
          if (options.startAtMs === undefined) {
            // A changed selection must not open the old tracks after a late GET.
            setStartWait('resume')
            const position = await Promise.race([readResumePosition(offer, saveBinding, read.signal), cancelled])
            if (position === null || read.signal.aborted || !stillCurrent()) return
            startPosition = position
            setResumePositionMs(position)
          }
        } finally {
          cancelWaitingStart.current = null
          setStartWait(null)
        }
      }
      revealPlayer.current = !replacingPlayback
      // A second track change can arrive before MANIFEST_PARSED applies the
      // HLS start position. The empty element's zero is not a seek to zero.
      const awaitingHlsStart = session && video.readyState === video.HAVE_NOTHING && video.currentTime === 0
      const initialPositionMs = options.startAtMs !== undefined
        ? Math.max(0, Math.round(options.startAtMs))
        : replacingPlayback && !awaitingHlsStart && Number.isFinite(video.currentTime)
          ? Math.max(0, Math.round(video.currentTime * 1000))
          : Math.max(0, Math.round(startPosition))
      const playbackPositionSeconds = initialPositionMs / 1000
      let priorCleanupOk = true
      if (replacingPlayback) {
        setMessage('Releasing the previous playback owner…')
        priorCleanupOk = await stopCurrentPlayback({ keepSelection: true })
      }
      await applyAudioDestination(video, destinationId)
      if (!stillCurrent()) return
      const nativeMp4Playback = directPlaybackEligible && selectedSubtitleStreamIndex === null
        && selectedAudioStreamIndex === (audioTracks[0]?.stream_index ?? null)
        && (offer.video_codec === 'h264'
          ? supportsAvcFile(type => video.canPlayType(type) !== '', audioTracks[0]?.codec_string ?? null)
          : video.canPlayType(directPlaybackMimeType) !== '')
      if (nativeMp4Playback) {
        setMessage('Opening the original file for direct playback…')
        // Conservative issue time: capture immediately before the first
        // content-ticket request, before any network latency.
        const ticketIssuedAtMs = Date.now()
        const ticketResponse = await apiFetch(
          `/api/v1/media/offers/${encodeURIComponent(offer.offer_id)}/content-ticket`,
          { method: 'POST' },
        )
        if (!ticketResponse.ok) throw await responseError(ticketResponse)
        const ticket = await ticketResponse.json() as { content_url: string; expires_in: number }
        const directContentUrl = validateDirectContentUrl(
          ticket.content_url,
          offer.offer_id,
          window.location.href,
        )
        await owner.openLease({
          offerId: offer.offer_id,
          encoderId: 'direct',
          destinationId,
        })
        leaseOpened = true
        if (!(await waitForStopReachable())) {
          throw new Error('The Stop control is not operable; playback cannot start.')
        }
        hlsRef.current?.destroy()
        hlsRef.current = null
        setSession(null)
        setDirectPlaybackOffer(offer)
        progressBinding.current = saveBinding
        setSaveNotice('')
        lastProgressResponse.current = null
        directOfferRef.current = offer
        const bindingAtOpen = owner.getSnapshot().binding
        if (!bindingAtOpen) throw new Error('The direct playback lease binding is unavailable.')
        clearDirectTicketRenewal()
        let ticketRenewalFailed = false
        let cleanupTicketRenewal: () => void = () => {}
        cleanupTicketRenewal = startDirectTicketRenewal({
          offerId: offer.offer_id,
          expiresIn: ticket.expires_in,
          issuedAtMs: ticketIssuedAtMs,
          fetchImpl: apiFetch,
          active: () => {
            const currentOwner = ownerRef.current
            const snapshot = owner.getSnapshot()
            const currentBinding = snapshot.binding
            return currentOwner === owner
              && snapshot.leaseActive
              && currentBinding !== null
              && currentBinding.offerId === offer.offer_id
              && currentBinding.sessionId === bindingAtOpen.sessionId
              && currentBinding.generation === bindingAtOpen.generation
              && directOfferRef.current?.offer_id === offer.offer_id
          },
          onFailure: reason => {
            ticketRenewalFailed = true
            if (directTicketCleanupRef.current === cleanupTicketRenewal) {
              directTicketCleanupRef.current = null
            }
            cleanupTicketRenewal()
            // Capture the same position as the teardown save, before load() clears it.
            if (video.readyState >= 2 && Number.isFinite(video.currentTime)) {
              setResumePositionMs(Math.floor(video.currentTime * 1000))
            }
            setMessage('Playback stopped.')
            const detail = reason.startsWith('Direct media ticket renewal failed.')
              ? 'The controller could not be reached for ticket renewal.'
              : reason
            setDirectError(`Playback stopped: ${detail} Check your connection and access, then try Start playback again.`)
            void stopCurrentPlayback({ keepSelection: true }).catch(() => {})
          },
        })
        if (ticketRenewalFailed) {
          cleanupTicketRenewal()
          return // The failure callback is already closing this lease.
        }
        directTicketCleanupRef.current = cleanupTicketRenewal
        const metadata = new Promise<void>((resolve, reject) => {
          let timer = 0
          const cleanup = () => {
            window.clearTimeout(timer)
            video.removeEventListener('loadedmetadata', onLoaded)
            video.removeEventListener('error', onError)
          }
          const onLoaded = () => {
            cleanup()
            resolve()
          }
          const onError = () => {
            cleanup()
            reject(new Error('This media is unavailable or the browser could not open it.'))
          }
          timer = window.setTimeout(() => {
            cleanup()
            reject(new Error('Direct media metadata timed out.'))
          }, 15_000)
          video.addEventListener('loadedmetadata', onLoaded, { once: true })
          video.addEventListener('error', onError, { once: true })
        })
        try {
          video.src = directContentUrl.href
          video.load()
          await metadata
        } catch (error) {
          if (leaseOpened) {
            owner.observeFailure(
              error instanceof Error ? error.message : 'Direct media failed to load.',
            )
            await stopCurrentPlayback({ keepSelection: true })
            leaseOpened = false
            if (!ticketRenewalFailed) {
              const detail = error instanceof Error ? error.message : 'This media is unavailable.'
              setMessage('Playback stopped.')
              setDirectError(`${detail} Check the source, then try Start playback again or choose another title.`)
            }
            return
          }
          throw error
        }
        owner.attachMedia(video)
        // A fresh open binding is initial Ready with sequence 0, which only
        // admits an explicit play request; resuming after a confirmed pause
        // uses the resume operation from the transport control.  The initial
        // resume position is an effect and runs only after admission.
        const control = await owner.requestPlay(video, {
          operation: 'play',
          beforePlay: () => {
            if (playbackPositionSeconds > 0) video.currentTime = playbackPositionSeconds
          },
        })
        if (!control.accepted) {
          throw new Error(control.reason ?? 'The playback owner refused the play request.')
        }
        setMessage(
          (control.error
            ? 'Press Play to start direct playback.'
            : 'Playback requested; waiting for the player to confirm playback.')
          + (priorCleanupOk ? '' : ' The previous HLS session will expire automatically.'),
        )
        return
      }
      setMessage('Preparing the selected tracks and HLS ladder…')
      const HlsRuntime = (await import('hls.js')).default
      const mediaSource = HlsRuntime.getMediaSource()
      if (!HlsRuntime.isSupported() || !mediaSource
          || !supportsHlsOutput(type => mediaSource.isTypeSupported(type), audioTracks.length > 0)) {
        const codecs = audioTracks.length ? 'H.264 video and AAC audio' : 'H.264 video'
        const guidance = `This browser cannot play the converted stream. Try a browser that supports ${codecs} through Media Source Extensions.`
        setDirectError(guidance)
        setMessage(guidance)
        return
      }
      const jobAbort = new AbortController()
      hlsJobAbortRef.current?.abort()
      hlsJobAbortRef.current = jobAbort
      let created: HlsSessionResponse
      try {
        const prepared = await prepareHlsSession({
          fetchImpl: apiFetch,
          postPath: `/api/v1/media/offers/${encodeURIComponent(offer.offer_id)}/hls`,
          body: {
            audio_stream_index: selectedAudioStreamIndex,
            subtitle_stream_index: selectedSubtitleStreamIndex,
          },
          signal: jobAbort.signal,
          onProgress: progress => {
            if (!jobAbort.signal.aborted) setMessage(progress)
          },
        })
        created = prepared.session
        if (jobAbort.signal.aborted) {
          try {
            await closeHlsSession(created.session_id, true)
          } catch {
            // The prepared session expires automatically if cleanup fails.
          }
          return
        }
      } catch (error) {
        if (!jobAbort.signal.aborted && !isHlsJobAbortError(error)) {
          const detail = error instanceof Error ? error.message : 'HLS preparation failed.'
          setDirectError(detail.includes('HLS package could not be safely prepared')
            ? 'The controller could not convert this video. Try a directly playable title or ask the administrator to check the transcoder.'
            : detail)
        }
        throw error
      } finally {
        if (hlsJobAbortRef.current === jobAbort) hlsJobAbortRef.current = null
      }
      createdHlsSessionId = created.session_id
      setMessage('HLS stream ready; opening playback ownership…')
      let masterUrl: URL
      try {
        masterUrl = validateHlsSessionUrl(
          created.master_url,
          created.session_id,
          window.location.href,
        )
      } catch (error) {
        try {
          await closeHlsSession(created.session_id)
        } catch {
          // The HLS session expires automatically if cleanup fails.
        }
        createdHlsSessionId = null
        throw new Error(
          error instanceof Error
            ? `HLS master URL was rejected: ${error.message}`
            : 'HLS master URL was rejected by the playback safety check.',
        )
      }
      try {
        await owner.openLease({
          offerId: offer.offer_id,
          encoderId: created.session_id,
          destinationId,
        })
        leaseOpened = true
        if (!(await waitForStopReachable())) {
          throw new Error('The Stop control is not operable; playback cannot start.')
        }
      } catch (error) {
        try {
          await closeHlsSession(created.session_id)
        } catch {
          // The HLS session expires automatically if cleanup fails.
        }
        createdHlsSessionId = null
        throw error
      }
      setResumePositionMs(initialPositionMs)
      progressBinding.current = saveBinding
      setSaveNotice('')
      lastProgressResponse.current = null
      hlsSessionIdRef.current = created.session_id
      setSession(created)
      setDirectPlaybackOffer(null)
      directOfferRef.current = null
      const token = getToken()
      hlsRef.current?.destroy()
      hlsRef.current = null
      video.pause()
      video.removeAttribute('src')
      video.load()
      const hlsHandle: { current: Hls | null } = { current: null }
      const hls = new HlsRuntime({
        autoStartLoad: false,
        startPosition: playbackPositionSeconds,
        maxBufferLength: 2,
        maxMaxBufferLength: 3,
        maxBufferSize: 256 * 1024,
        backBufferLength: 0,
        xhrSetup(xhr, url) {
          try {
            validateHlsSessionUrl(url, created.session_id, window.location.href)
          } catch (error) {
            const failureMessage = `HLS playback stopped: unsafe media request URL rejected (${error instanceof Error ? error.message : 'validation failed'}).`
            const activeHls = hlsHandle.current
            if (activeHls && hlsRef.current === activeHls) {
              hlsRef.current = null
              activeHls.destroy()
              owner.observeFailure(failureMessage)
              setMessage(failureMessage)
              void stopCurrentPlayback({ keepSelection: true })
            }
            throw new Error(failureMessage)
          }
          if (token) xhr.setRequestHeader('Authorization', `Bearer ${token}`)
        },
      })
      hlsHandle.current = hls
      hlsRef.current = hls
      owner.attachMedia(video)
      hls.on(HlsRuntime.Events.ERROR, (_event, data) => {
        const failureMessage = hlsFailureMessage(data)
        if (!failureMessage) return
        if (hlsRef.current !== hls) return
        hlsRef.current = null
        hls.destroy()
        owner.observeFailure(failureMessage)
        const stillShowingFailure = setMessage(failureMessage)
        void stopCurrentPlayback({ keepSelection: true }).then(cleanupOk => {
          if (!cleanupOk && hlsRef.current === null && stillShowingFailure()) {
            setMessage(`${failureMessage} The playback session could not be closed and will expire automatically.`)
          }
        })
      })
      hls.on(HlsRuntime.Events.MANIFEST_PARSED, () => {
        if (hlsRef.current !== hls) return
        setMessage(`Manifest ready; requesting playback (${created.variants.length} adaptive rendition(s) available).`)
        if (ownerRef.current !== owner || !owner.hasActiveLease()) return
        void owner.requestPlay(video, {
          operation: 'play',
          beforePlay: () => {
            if (playbackPositionSeconds > 0) video.currentTime = playbackPositionSeconds
            hls.startLoad(playbackPositionSeconds)
          },
        }).then(result => {
          if (hlsRef.current !== hls || ownerRef.current !== owner || !owner.hasActiveLease()) return
          if (!result.accepted) {
            setMessage(result.reason ?? 'The playback owner refused the play request.')
            void stopCurrentPlayback({ keepSelection: true })
          } else if (result.error) setMessage('Press Play to start playback.')
        })
      })
      hls.loadSource(masterUrl.href)
      hls.attachMedia(video)
    } catch (error) {
      if (leaseOpened) {
        await stopCurrentPlayback({ keepSelection: true }).catch(() => {})
      } else if (createdHlsSessionId) {
        try {
          await closeHlsSession(createdHlsSessionId)
        } catch {
          // The HLS session expires automatically if cleanup fails.
        }
      }
      if (!isHlsJobAbortError(error)) {
        setMessage(error instanceof Error ? error.message : 'Could not start playback.')
      }
    } finally {
      startInFlightRef.current = false
      setLocalStartPending(false)
      setBusy(false)
    }
  }

  function saveProgress(force: boolean, keepalive = false) {
    const video = videoRef.current
    const directOffer = directOfferRef.current
    const hlsSessionId = hlsSessionIdRef.current
    const binding = progressBinding.current
    const previous = progressWrite.current
    if ((!hlsSessionId && !directOffer) || !video || !Number.isFinite(video.duration) || video.duration <= 0
        || !Number.isFinite(video.currentTime) || !binding || binding.token !== getToken()) return previous
    const now = Date.now()
    if (!force && (previous || now - lastProgressWriteAtRef.current < 15_000)) return previous
    const positionMs = Math.max(0, Math.floor(video.currentTime * 1000))
    const durationMs = Math.max(1_000, Math.floor(video.duration * 1000))
    const progressKey = `${hlsSessionId ?? directOffer?.offer_id}:${positionMs}:${durationMs}`
    const sample = (binding.sample ?? 0) + 1
    binding.sample = sample
    lastProgressWriteAtRef.current = now
    const body = JSON.stringify({
      ...(hlsSessionId ? { session_id: hlsSessionId } : { offer_id: directOffer?.offer_id }),
      position_ms: positionMs,
      duration_ms: durationMs,
    })
    // Snapshot before teardown. Serialize forced samples in capture order, not
    // position order: an intentional rewind can be the latest checkpoint.
    const send = async () => {
      if (progressBinding.current !== binding || binding.token !== getToken()) return
      if (progressKey === lastProgressResponse.current?.key) return
      try {
        const response = await apiFetch('/api/v1/media/progress', {
          method: 'POST', keepalive, headers: { 'Content-Type': 'application/json' }, body,
        })
        if (!response.ok) return
        const result: unknown = await response.json().catch(() => null)
        if (progressBinding.current !== binding || binding.token !== getToken()) return
        const receipt = response.status === 200 ? matchingReceipt(result, binding, positionMs, durationMs) : null
        if (receipt && (!binding.latest || receipt.time > binding.latest)) {
          binding.latest = receipt.time
          binding.scope = receipt.scope
          lastProgressResponse.current = { key: progressKey, receipt }
        } else {
          lastProgressResponse.current = { key: progressKey, receipt: null }
        }
      } catch {
        // A failed earlier save must not suppress the final Stop sample.
      }
    }
    const position = formatPlaybackTime(positionMs / 1000)
    if (force) setSaveNotice(`Saving progress at ${position}. Leaving this page now may lose progress. Title: ${binding.title}`)
    const write = previous ? previous.then(send) : send()
    progressWrite.current = write
    setPendingSave(force ? write : null)
    void write.finally(async () => {
      // An older Pause acknowledgement cannot confirm the queued Stop sample.
      if (progressWrite.current !== write) return
      progressWrite.current = null
      setCancelledSaveWait(null)
      setPendingSave(null)
      setSlowSave(null)
      const current = () => progressBinding.current === binding && binding.token === getToken() && binding.sample === sample
      if (!current()) return
      const last = lastProgressResponse.current
      const receipt = last?.key === progressKey ? last.receipt : null
      let confirmed = Boolean(receipt)
      // Multiple positions map to the same completion. Check the current native
      // row, never a provider fallback. This read does not hold the write queue.
      if (force && receipt?.watched) {
        confirmed = false
        completionRead.current?.abort()
        const controller = new AbortController()
        completionRead.current = controller
        try {
          const response = await apiFetch(
            `/api/v1/media/progress?work_id=${encodeURIComponent(binding.workId)}&edition_id=${encodeURIComponent(binding.editionId)}`,
            { cache: 'no-store', signal: controller.signal },
          )
          const row = response.status === 200 ? matchingReceipt(await response.json(), binding, positionMs, durationMs) : null
          confirmed = row?.time === receipt.time
        } catch { /* A missing readback cannot confirm completion. */ }
        if (completionRead.current !== controller) return
        completionRead.current = null
        if (!current()) return
      }
      if (confirmed) {
        const message = receipt?.watched ? 'Marked as watched.' : `Progress saved at ${position}.`
        setSaveNotice(force ? `${message} Title: ${binding.title}` : '')
      } else {
        setSaveNotice(`Could not confirm progress at ${position}. Playback may resume from an earlier point. Title: ${binding.title}`)
      }
    })
    return write
  }

  function syncPlaybackClock() {
    const video = videoRef.current
    if (!video) return
    if (Number.isFinite(video.currentTime)) setPlaybackPosition(video.currentTime)
    if (Number.isFinite(video.duration)) setPlaybackDuration(video.duration)
  }

  function onVideoTimeUpdate() {
    void saveProgress(false)
    syncPlaybackClock()
  }

  async function handlePlayControl() {
    const owner = ownerRef.current
    const video = videoRef.current
    if (!owner || !video) {
      setMessage(playbackCoreUnavailable() ?? 'The video element is unavailable.')
      return
    }
    const result = await owner.requestPlay(video, {
      operation: playbackSnapshot.state === 3 ? 'resume' : 'play',
    })
    if (!result.accepted) {
      setMessage(result.reason ?? 'The playback owner refused the play request.')
    } else if (result.error) {
      setMessage(result.error)
    } else {
      setMessage('Play requested; waiting for the player to confirm playback.')
    }
  }

  function handlePauseControl() {
    const owner = ownerRef.current
    const video = videoRef.current
    if (!owner || !video) {
      setMessage(playbackCoreUnavailable() ?? 'The video element is unavailable.')
      return
    }
    const result = owner.requestPause(video)
    if (!result.accepted) {
      setMessage(result.reason ?? 'The playback owner refused the pause request.')
    } else {
      setMessage('Pause requested; waiting for the player to confirm paused state.')
    }
  }

  function handleSeekControl() {
    const owner = ownerRef.current
    const video = videoRef.current
    if (!owner || !video) {
      setMessage(playbackCoreUnavailable() ?? 'The video element is unavailable.')
      return
    }
    const target = seekPosition ?? playbackPosition
    const result = owner.requestSeek(video, Math.max(0, target))
    if (!result.accepted) {
      setMessage(result.reason ?? 'The playback owner refused the seek request.')
    } else {
      setMessage('Seek requested; waiting for the player to confirm the new position.')
      setSeekPosition(null)
    }
  }

  async function handleStopControl() {
    const owner = ownerRef.current
    if (owner) owner.requestStop()
    setBusy(true)
    setMessage('Stopping playback…')
    try {
      const cleanupOk = await stopCurrentPlayback()
      setResumePositionMs(0)
      setMessage(cleanupOk
        ? 'Playback stopped.'
        : 'Playback stopped; the previous playback session will expire automatically.')
    } finally {
      setBusy(false)
    }
  }

  async function handleDestinationChange(nextId: string) {
    if (!nextId || nextId === selectedDestinationId || outputLossHandlingRef.current) return
    const owner = ownerRef.current
    const video = videoRef.current
    const positionMs = video && Number.isFinite(video.currentTime)
      ? Math.max(0, Math.round(video.currentTime * 1000))
      : resumePositionMs
    const hadActiveLease = Boolean(owner?.hasActiveLease())
    setSelectedDestinationId(nextId)
    if (!hadActiveLease || !pendingOffer) return
    setMessage('Audio destination changed; re-establishing playback ownership…')
    setBusy(true)
    try {
      await stopCurrentPlayback({ keepSelection: true })
      setResumePositionMs(positionMs)
      await startPlayback({ destinationId: nextId, startAtMs: positionMs })
    } finally {
      setBusy(false)
    }
  }

  const handleLeaseLost = (reason: string) => {
    setMessage(`Playback stopped: ${reason}`)
    void stopCurrentPlayback({ keepSelection: true })
  }

  const handleMediaFailure = (failureMessage: string) => {
    setMessage(failureMessage)
    void stopCurrentPlayback({ keepSelection: true })
  }

  const handleAudioOutputLoss = (reason: string) => {
    if (outputLossHandlingRef.current) return
    outputLossHandlingRef.current = true
    // Drop the selection so playback cannot continue or resume on a silent
    // fallback output. A fresh explicit user choice is required.
    setSelectedDestinationId('')
    setMessage(`Playback stopped: ${reason}. Select an audio output explicitly, then start playback again.`)
    setBusy(true)
    void stopCurrentPlayback({ keepSelection: true, releaseReason: 'lost' })
      .catch(() => {})
      .finally(() => {
        outputLossHandlingRef.current = false
        setBusy(false)
      })
  }

  leaseLostHandlerRef.current = handleLeaseLost
  mediaFailureHandlerRef.current = handleMediaFailure
  outputLossHandlerRef.current = handleAudioOutputLoss

  const activeLease = playbackSnapshot.leaseActive
  const binding = playbackSnapshot.binding
  const localPlaybackActive = Boolean(
    playbackSnapshot.leaseActive || playbackSnapshot.binding || session || directPlaybackOffer,
  )
  const confirmedStateLabel = activeLease && session && waitingSession === session
    && playbackSnapshot.state === INTENT_STATE.PLAYING
    ? 'Buffering'
    : INTENT_STATE_LABELS[playbackSnapshot.state]
  const pendingLabel = pendingOpLabel(playbackSnapshot.pending)
  const coreSourceLabel = coreStatus === 'loading'
    ? 'Loading Rust WASM…'
    : coreStatus === 'ready'
      ? 'Rust WASM'
      : 'Unavailable'
  const seekMax = Number.isFinite(playbackDuration) && playbackDuration > 0
    ? playbackDuration
    : Math.max(playbackPosition, 1)
  const displayedSeek = Math.min(seekPosition ?? playbackPosition, seekMax)
  const destinationOptions = destinations.filter(destination => destination.id !== 'default')
  const saveStalled = pendingSave !== null && slowSave === pendingSave
  const startCancelled = pendingOffer !== null && pendingOffer === cancelledOffer
  const canCancelStart = startWait !== null
  const retryAfterSave = !localPlaybackActive && (saveStalled || (pendingSave !== null && cancelledSaveWait === pendingSave))
  const startDisabled = busy || retryAfterSave || coreStatus !== 'ready' || selectedDestinationId === '' || kodiReceiverBound
  const selectedDestinationMissing = selectedDestinationId !== ''
    && selectedDestinationId !== 'default'
    && !destinations.some(destination => destination.id === selectedDestinationId)

  return (
    <section className="mx-auto max-w-5xl space-y-6">
      <header>
        <h1 className="text-2xl font-semibold text-oz-text">Media</h1>
        <p className="mt-2 text-sm text-oz-muted">
          Browse or search this account’s indexed catalog and play a ready, authorized offer directly or through adaptive HLS.
        </p>
      </header>

      <form onSubmit={search} className="flex flex-col gap-3 lg:flex-row">
        <label htmlFor="media-query" className="sr-only">Search media</label>
        <input
          id="media-query" value={query} onChange={event => setQuery(event.target.value)}
          maxLength={200} placeholder="Search title prefix"
          className="min-w-0 flex-1 rounded-md border border-zinc-700 bg-zinc-900 px-3 py-2 text-oz-text"
        />
        <div className="flex flex-wrap gap-2">
          <button type="button" disabled={busy} onClick={() => void browseCatalog()} className="rounded-md border border-zinc-700 px-4 py-2 font-medium text-zinc-200 disabled:opacity-50">
            Browse catalog
          </button>
          <button disabled={busy || !query.trim()} className="rounded-md bg-emerald-500 px-4 py-2 font-medium text-zinc-950 disabled:opacity-50">
            Search catalog
          </button>
          <button
            type="button" disabled={busy || !query.trim()} onClick={() => void searchSeerr()}
            className="rounded-md border border-zinc-700 px-4 py-2 font-medium text-zinc-200 disabled:opacity-50"
          >Search Seerr</button>
        </div>
      </form>

      <p role="status" aria-live="polite" className="text-sm text-oz-muted">
        {message}
        {catalogQuery !== null && catalogQuery !== query.trim() && (
          catalogQuery ? <> Results for “<bdi>{catalogQuery.match(/.{1,12}/gu)?.map((part, i) => (
            <span key={i}>{i > 0 && <wbr />}{part}</span>
          ))}</bdi>”.</> : ' Showing the full catalog.'
        )}
      </p>

      <ContinueWatching
        key={user?.id || user?.username}
        refreshOnReturn={!busy && !pendingOffer && !localPlaybackActive && !kodiReceiverBound}
        disabled={busy}
        onSelect={item => void play({
          title: item.title,
          media_type: item.media_type,
          provider: item.provider,
          provider_item_id: item.provider_item_id,
          freshness: 'fresh',
          media_identity: { work_id: item.work_id, edition_id: item.edition_id },
        })}
      />

      <section aria-labelledby="media-watchlist-heading" className="space-y-3 rounded-md border border-zinc-800 p-4">
        <div>
          <h2 id="media-watchlist-heading" className="font-medium text-oz-text">Watchlist</h2>
          <p className="text-xs text-oz-muted">Saving a work does not request it or start playback. Use its stable TMDB ID to save a movie that is not in your catalog yet.</p>
        </div>
        <form onSubmit={event => void saveUnavailableMovie(event)} className="flex flex-wrap gap-2">
          <label className="flex min-w-40 flex-1 flex-col gap-1 text-xs text-oz-muted">
            TMDB movie ID
            <input
              aria-label="TMDB movie ID" inputMode="numeric" pattern="[1-9][0-9]{0,11}"
              maxLength={12} value={tmdbId} onChange={event => setTmdbId(event.target.value)}
              className="rounded-md border border-zinc-700 bg-zinc-900 px-3 py-2 text-sm text-oz-text"
            />
          </label>
          <label className="flex min-w-48 flex-1 flex-col gap-1 text-xs text-oz-muted">
            Movie title
            <input
              aria-label="Movie title" maxLength={300} value={watchTitle}
              onChange={event => setWatchTitle(event.target.value)}
              className="rounded-md border border-zinc-700 bg-zinc-900 px-3 py-2 text-sm text-oz-text"
            />
          </label>
          <button
            type="submit" disabled={busy || !tmdbId.trim() || !watchTitle.trim()}
            className="self-end rounded-md border border-emerald-700 px-3 py-2 text-sm text-emerald-300 disabled:opacity-40"
          >Save unavailable work</button>
        </form>
        {watchlist.length > 0 ? (
          <ul aria-label="Saved works" className="divide-y divide-zinc-800 rounded-md border border-zinc-800">
            {watchlist.map(entry => (
              <li key={entry.entry_id} className="flex items-center justify-between gap-4 p-3">
                <div className="min-w-0">
                  <div className="truncate text-sm text-oz-text">{entry.title}</div>
                  <div className="text-xs text-oz-muted">{entry.work_id}</div>
                </div>
                <button
                  type="button" disabled={busy} onClick={() => void removeWatch(entry)}
                  className="shrink-0 text-sm text-zinc-400 hover:text-red-300 disabled:opacity-40"
                >Remove</button>
              </li>
            ))}
          </ul>
        ) : <p className="text-xs text-oz-muted">No saved works.</p>}
      </section>

      {collections.length > 0 && (
        <section aria-labelledby="media-collections-heading" className="space-y-3 rounded-md border border-zinc-800 p-4">
          <div>
            <h2 id="media-collections-heading" className="font-medium text-oz-text">Imported collections</h2>
            <p className="text-xs text-oz-muted">Viewer-scoped Jellyfin collections and their ordered catalog membership.</p>
          </div>
          <ul className="divide-y divide-zinc-800 rounded-md border border-zinc-800">
            {collections.map(collection => (
              <li key={collection.collection_id} className="flex items-center justify-between gap-3 p-3">
                <div className="min-w-0">
                  <div className="truncate text-sm text-oz-text">{collection.title}</div>
                  <div className="text-xs text-oz-muted">{collection.member_count} items</div>
                </div>
                <button type="button" disabled={busy} onClick={() => void openCollection(collection)}
                  className="shrink-0 rounded-md border border-zinc-700 px-3 py-1.5 text-sm text-zinc-300 disabled:opacity-40">
                  View items
                </button>
              </li>
            ))}
          </ul>
          {selectedCollection && (
            <div className="space-y-2 rounded-md bg-zinc-950 p-3">
              <div className="flex items-center justify-between gap-3">
                <h3 className="font-medium text-oz-text">{selectedCollection.title}</h3>
                <button type="button" onClick={() => setSelectedCollection(null)} className="text-sm text-zinc-400">Close</button>
              </div>
              <MigratedArtwork entityType="collection" entityId={selectedCollection.collection_id}
                alt={`${selectedCollection.title} artwork`} className="max-h-64 max-w-full rounded object-contain" />
              {typeof selectedCollection.metadata.Overview === 'string' && (
                <p className="text-sm text-zinc-300">{selectedCollection.metadata.Overview}</p>
              )}
              <ol className="list-inside list-decimal space-y-1 text-sm text-zinc-300">
                {selectedCollection.member_items.map(item => (
                  <li key={item.provider_item_id}>
                    {item.title ?? item.provider_item_id}
                    {item.release_year ? ` (${item.release_year})` : ''}
                    <span className="ml-2 text-xs text-zinc-500">{item.media_type ?? 'catalog item'}</span>
                  </li>
                ))}
              </ol>
              {selectedCollection.member_provider_item_ids.length < selectedCollection.member_count && (
                <button type="button" disabled={busy} onClick={() => void loadMoreCollectionMembers()}
                  className="rounded-md border border-zinc-700 px-3 py-1.5 text-sm text-zinc-300 disabled:opacity-40">
                  Load more items
                </button>
              )}
            </div>
          )}
        </section>
      )}

      {items.length > 0 && (
        <ul ref={catalogResults} tabIndex={-1} aria-label="Catalog results" className="scroll-mt-4 divide-y divide-zinc-800 rounded-md border border-zinc-800">
          {items.map((item, index) => (
            <li key={`${item.provider}:${item.provider_item_id}`} className="flex flex-col justify-between gap-4 p-3 lg:flex-row lg:items-center">
              <div className="min-w-0">
                <MigratedArtwork entityType="item" entityId={item.provider_item_id}
                  alt={`${item.title} artwork`} className="mb-2 h-28 w-20 rounded object-cover" />
                <div className="truncate font-medium text-oz-text">{item.title}{item.release_year ? ` (${item.release_year})` : ''}</div>
                {labels[index] && (
                  <div className="text-sm text-oz-text wrap-anywhere"><bdi>{labels[index]}</bdi></div>
                )}
                <div className="text-xs text-oz-muted">{item.media_type} · {item.provider} · {item.freshness}</div>
                {item.media_identity && watchlist.some(entry => entry.work_id === item.media_identity?.work_id) && (
                  <div className="text-xs text-emerald-300">Saved work found in this catalog</div>
                )}
              </div>
              <div className="flex shrink-0 flex-wrap gap-2">
                {item.media_identity && (
                  <button
                    type="button" disabled={busy || watchlist.some(entry => entry.work_id === item.media_identity?.work_id)}
                    onClick={() => void saveWatch(item.media_identity!.work_id, item.title, item.media_type)}
                    className="rounded-md border border-zinc-700 px-3 py-1.5 text-sm text-zinc-300 disabled:opacity-40"
                  >{watchlist.some(entry => entry.work_id === item.media_identity?.work_id) ? 'Saved' : 'Save'}</button>
                )}
                <button
                  type="button" disabled={busy || item.freshness !== 'fresh'}
                  onClick={() => void openMetadataEditor(item)}
                  className="rounded-md border border-zinc-700 px-3 py-1.5 text-sm text-zinc-300 disabled:opacity-40"
                >Edit metadata</button>
                <button
                  type="button" disabled={busy || item.freshness !== 'fresh' || coreStatus !== 'ready'}
                  onClick={() => void play(item)}
                  className="rounded-md border border-emerald-700 px-3 py-1.5 text-sm text-emerald-300 hover:border-emerald-600 hover:bg-emerald-950 disabled:opacity-40"
                >Play</button>
              </div>
            </li>
          ))}
        </ul>
      )}
      {metadataEditor && (
        <section aria-labelledby="metadata-editor-heading" className="space-y-4 rounded-md border border-zinc-700 p-4">
          <div className="flex items-start justify-between gap-4">
            <div>
              <h2 id="metadata-editor-heading" className="font-medium text-oz-text">
                Metadata: {metadataEditor.item.title}
              </h2>
              <p className="text-xs text-oz-muted">
                Provider facts below are read-only. Corrections are scoped to your account and survive catalog rescans.
              </p>
            </div>
            <button type="button" onClick={() => setMetadataEditor(null)} className="text-sm text-zinc-400 hover:text-zinc-200">
              Close
            </button>
          </div>
          <dl className="grid gap-2 rounded bg-zinc-950 p-3 text-xs sm:grid-cols-2">
            {(['Overview', 'OriginalTitle', 'OfficialRating', 'CommunityRating', 'Genres', 'Tags'] as const).map(key => (
              <div key={key} className="min-w-0">
                <dt className="font-medium text-zinc-400">Provider {key}</dt>
                <dd className="whitespace-pre-wrap break-words text-zinc-300">
                  {metadataText(metadataEditor.item.raw_reference?.[key]) || '—'}
                </dd>
              </div>
            ))}
          </dl>
          <form onSubmit={event => void saveMetadata(event)} className="grid gap-3 sm:grid-cols-2">
            {metadataEditor.item.provider === 'ozma-local' && (
              <div className="grid gap-3 rounded border border-amber-900/60 bg-zinc-950 p-3 sm:col-span-2 sm:grid-cols-2">
                <p className="text-sm text-zinc-300 sm:col-span-2">
                  Reviewed identity links this exact file to a shared work. Titles do not create links;
                  rescanning changed file bytes clears this review.
                </p>
                <label className="flex flex-col gap-1 text-sm text-zinc-300">
                  External ID namespace
                  <select value={metadataEditor.identityNamespace}
                    onChange={event => setMetadataEditor({ ...metadataEditor, identityNamespace: event.target.value })}
                    className="rounded border border-zinc-700 bg-zinc-900 px-3 py-2 text-oz-text">
                    {metadataEditor.item.media_type === 'movie' ? <>
                      <option value="tmdb">TMDB</option><option value="imdb">IMDb</option>
                    </> : metadataEditor.item.media_type === 'series' ? <>
                      <option value="tvdb">TVDB</option><option value="tmdb">TMDB</option>
                    </> : <option value="tvdb">TVDB</option>}
                  </select>
                </label>
                <label className="flex flex-col gap-1 text-sm text-zinc-300">
                  Reviewed external ID
                  <input maxLength={32} value={metadataEditor.identityExternalId}
                    onChange={event => setMetadataEditor({ ...metadataEditor, identityExternalId: event.target.value })}
                    className="rounded border border-zinc-700 bg-zinc-900 px-3 py-2 text-oz-text" />
                </label>
                <div className="flex items-end gap-2 sm:col-span-2">
                  <button type="button" disabled={busy} onClick={() => void saveReviewedIdentity()}
                    className="rounded-md border border-amber-700 px-4 py-2 font-medium text-amber-200 disabled:opacity-50">
                    Save reviewed identity
                  </button>
                  <button type="button" disabled={busy || !metadataEditor.identityExternalId.trim()}
                    onClick={() => void checkIdentityCandidates()}
                    className="rounded-md border border-zinc-700 px-4 py-2 text-sm text-zinc-300 disabled:opacity-50">
                    Check linked items
                  </button>
                  {metadataEditor.item.reviewed_identity && (
                    <span className="text-xs text-zinc-400">
                      Reviewed by {metadataEditor.item.reviewed_identity.reviewed_by}
                    </span>
                  )}
                </div>
                {identityCandidates && identityCandidateKey ===
                  `${metadataEditor.item.media_type}:${metadataEditor.identityNamespace}:${metadataEditor.identityExternalId.trim()}` && (
                  <div className="space-y-2 rounded border border-zinc-800 p-3 sm:col-span-2">
                    <p className="text-sm text-zinc-300">
                      Fresh items with this exact identity will share one work while keeping separate editions.
                      If one is a different work, open it and correct its external ID before linking this file.
                    </p>
                    {identityCandidates.truncated && (
                      <p className="text-xs text-amber-300">Showing the first 50 matching catalog items.</p>
                    )}
                    <ul className="divide-y divide-zinc-800">
                      {identityCandidates.items.map(candidate => {
                        const current = candidate.provider === metadataEditor.item.provider
                          && candidate.provider_item_id === metadataEditor.item.provider_item_id
                        return (
                          <li key={`${candidate.provider}:${candidate.provider_item_id}`}
                            className="flex items-center justify-between gap-3 py-2 text-sm">
                            <span className="min-w-0 truncate text-zinc-300">
                              {candidate.title}{candidate.release_year ? ` (${candidate.release_year})` : ''}
                              <span className="ml-2 text-xs text-zinc-500">
                                {candidate.media_type} · {candidate.provider}
                              </span>
                              {current && <span className="ml-2 text-xs text-amber-300">Current item</span>}
                            </span>
                            {!current && (
                              <button type="button" disabled={busy}
                                onClick={() => void openMetadataEditor(candidate)}
                                className="shrink-0 rounded border border-zinc-700 px-2 py-1 text-xs text-zinc-300 disabled:opacity-50">
                                Review item
                              </button>
                            )}
                          </li>
                        )
                      })}
                    </ul>
                  </div>
                )}
              </div>
            )}
            <label className="flex flex-col gap-1 text-sm text-zinc-300 sm:col-span-2">
              Local overview correction
              <textarea maxLength={20_000} rows={4} value={metadataEditor.overview}
                onChange={event => setMetadataEditor({ ...metadataEditor, overview: event.target.value })}
                className="rounded border border-zinc-700 bg-zinc-900 px-3 py-2 text-oz-text" />
            </label>
            <label className="flex flex-col gap-1 text-sm text-zinc-300">
              Local original title correction
              <input maxLength={500} value={metadataEditor.originalTitle}
                onChange={event => setMetadataEditor({ ...metadataEditor, originalTitle: event.target.value })}
                className="rounded border border-zinc-700 bg-zinc-900 px-3 py-2 text-oz-text" />
            </label>
            <label className="flex flex-col gap-1 text-sm text-zinc-300">
              Local official rating correction
              <input maxLength={500} value={metadataEditor.officialRating}
                onChange={event => setMetadataEditor({ ...metadataEditor, officialRating: event.target.value })}
                className="rounded border border-zinc-700 bg-zinc-900 px-3 py-2 text-oz-text" />
            </label>
            <label className="flex flex-col gap-1 text-sm text-zinc-300">
              Local genres (one per line)
              <textarea rows={3} value={metadataEditor.genres}
                onChange={event => setMetadataEditor({ ...metadataEditor, genres: event.target.value })}
                className="rounded border border-zinc-700 bg-zinc-900 px-3 py-2 text-oz-text" />
            </label>
            <label className="flex flex-col gap-1 text-sm text-zinc-300">
              Local tags (one per line)
              <textarea rows={3} value={metadataEditor.tags}
                onChange={event => setMetadataEditor({ ...metadataEditor, tags: event.target.value })}
                className="rounded border border-zinc-700 bg-zinc-900 px-3 py-2 text-oz-text" />
            </label>
            <label className="flex flex-col gap-1 text-sm text-zinc-300">
              Local community rating correction (0–10)
              <input type="number" min="0" max="10" step="0.1" value={metadataEditor.communityRating}
                onChange={event => setMetadataEditor({ ...metadataEditor, communityRating: event.target.value })}
                className="rounded border border-zinc-700 bg-zinc-900 px-3 py-2 text-oz-text" />
            </label>
            <div className="flex items-end gap-2">
              <button type="submit" disabled={busy}
                className="rounded-md bg-emerald-500 px-4 py-2 font-medium text-zinc-950 disabled:opacity-50">
                Save local corrections
              </button>
              <button type="button" disabled={busy} onClick={() => void openMetadataEditor(metadataEditor.item)}
                className="rounded-md border border-zinc-700 px-3 py-2 text-sm text-zinc-300 disabled:opacity-50">
                Reload provider facts
              </button>
            </div>
          </form>
        </section>
      )}
      {(catalogCursor || catalogStale) && (
        <button
          type="button" disabled={busy} onClick={() => void loadNextCatalogPage()}
          className="rounded-md border border-zinc-700 px-4 py-2 text-sm text-zinc-200 disabled:opacity-50"
        >{catalogStale ? (catalogQuery ? 'Catalog changed. Restart search' : 'Catalog changed. Restart browse') : 'Load more'}</button>
      )}

      {(seerrItems.length > 0 || seerrMessage !== 'Search Seerr separately for movie works outside this catalog.') && (
        <section aria-label="Seerr results" className="space-y-2">
          <p role="status" className="text-sm text-oz-muted">{seerrMessage}</p>
          {seerrItems.length > 0 && (
            <ul className="divide-y divide-zinc-800 rounded-md border border-zinc-800">
              {seerrItems.map(item => {
                const saved = watchlist.some(entry => entry.work_id === item.work_id)
                return (
                  <li key={item.work_id} className="flex items-center justify-between gap-4 p-3">
                    <div className="min-w-0">
                      <div className="truncate font-medium text-oz-text">
                        {item.title}{item.release_year ? ` (${item.release_year})` : ''}
                      </div>
                      <div className="text-xs text-oz-muted">Seerr · {item.availability} · {item.work_id}</div>
                    </div>
                    <button
                      type="button" disabled={busy || saved}
                      onClick={() => void saveWatch(item.work_id, item.title, item.media_type)}
                      className="shrink-0 rounded-md border border-zinc-700 px-3 py-1.5 text-sm text-zinc-300 disabled:opacity-40"
                    >{saved ? 'Saved' : 'Save'}</button>
                  </li>
                )
              })}
            </ul>
          )}
        </section>
      )}

      {pendingOffer && (
        <section aria-labelledby="media-selection" className="flex flex-wrap items-end gap-3 rounded-md border border-zinc-800 p-4">
          <h2 id="media-selection" ref={selectionHeading} tabIndex={-1} className="w-full break-words font-medium text-oz-text">
            {pendingTitle}
          </h2>
          {directError && (
            <p ref={errorNotice} role="alert" className="w-full rounded-md border border-red-800 bg-red-950/30 p-3 text-sm text-red-200">
              {directError}
            </p>
          )}
          {!localPlaybackActive && !canCancelStart && !startCancelled && !retryAfterSave && resumePositionMs > 0 && (
            <p className="w-full text-sm text-oz-muted">Start playback resumes at {formatPlaybackTime(resumePositionMs / 1000)}.</p>
          )}
          <label className="flex min-w-56 flex-1 flex-col gap-1 text-sm text-oz-muted">
            Audio track
            <select
              value={selectedAudioStreamIndex ?? ''}
              disabled={localStartPending && !canCancelStart}
              onChange={event => setSelectedAudioStreamIndex(event.target.value ? Number(event.target.value) : null)}
              className="rounded-md border border-zinc-700 bg-zinc-900 px-3 py-2 text-oz-text"
            >
              {audioTracks.length === 0 && <option value="">No audio track</option>}
              {audioTracks.map(track => (
                <option key={track.stream_index} value={track.stream_index}>
                  {[track.language, track.channel_layout ?? `${track.channels} channels`, track.codec].filter(Boolean).join(' · ')}
                  {track.default ? ' · default' : ''}
                </option>
              ))}
            </select>
          </label>
          <label className="flex min-w-56 flex-1 flex-col gap-1 text-sm text-oz-muted">
            Subtitles (burned into video)
            <select
              value={selectedSubtitleStreamIndex ?? ''}
              disabled={localStartPending && !canCancelStart}
              onChange={event => setSelectedSubtitleStreamIndex(event.target.value ? Number(event.target.value) : null)}
              className="rounded-md border border-zinc-700 bg-zinc-900 px-3 py-2 text-oz-text"
            >
              <option value="">Off</option>
              {subtitleTracks.map(track => (
                <option
                  key={track.stream_index} value={track.stream_index}
                  disabled={!track.hls_burn_in_supported}
                >
                  {[track.language, track.role, track.kind, track.codec].filter(Boolean).join(' · ')}
                  {track.forced ? ' · forced' : ''}
                  {track.hearing_impaired ? ' · SDH' : ''}
                  {!track.hls_burn_in_supported ? ` · ${track.hls_burn_in_reason ?? 'unsupported'}` : ''}
                </option>
              ))}
            </select>
          </label>
          <button type="button" disabled={startDisabled} onClick={() => void startPlayback()} className="rounded-md bg-emerald-500 px-4 py-2 font-medium text-zinc-950 disabled:opacity-50">
            {activeLease && (session || directPlaybackOffer)
              ? 'Apply track changes'
              : binding ? 'Replay with new lease' : 'Start playback'}
          </button>
          {!localPlaybackActive && resumePositionMs > 0 && (
            <button type="button" disabled={startDisabled} onClick={() => void startPlayback({ startAtMs: 0 })}
              className="rounded-md border border-zinc-700 px-4 py-2 text-zinc-200 disabled:opacity-50">
              Start over
            </button>
          )}
        </section>
      )}

      <ManagedKodiReceiver
        pendingOffer={pendingOffer}
        localPlaybackActive={localPlaybackActive}
        localStartPending={localStartPending}
        onRemoteBoundChange={setKodiReceiverBound}
      />

      <section aria-labelledby="media-playback-owner-heading" className="space-y-3 rounded-md border border-zinc-800 p-4">
        <div role="status" aria-live="polite" aria-atomic="true" aria-label="Progress save" className="text-sm text-oz-text empty:sr-only">
          {startWait === 'save' ? 'Start is waiting for progress to save. Leaving this page now may lose progress. Cancelling Start keeps the save in progress.' : saveNotice}
          {startWait === 'resume' && ' Checking the latest playback position…'}
          {startCancelled && !retryAfterSave && !kodiReceiverBound && ' Start cancelled. Choose Start playback to check the latest position and try again.'}
          {saveStalled && ' Saving is taking longer than usual. Keep this page open until the save finishes or a warning appears.'}
          {retryAfterSave && pendingOffer && ' Playback will not start automatically. Please try Start playback again once saving finishes.'}
        </div>
        {canCancelStart && (
          <button type="button" onClick={() => cancelWaitingStart.current?.()} className="rounded-md border border-zinc-700 px-4 py-2 text-sm text-zinc-200">
            Cancel Start
          </button>
        )}
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div>
            <h2 id="media-playback-owner-heading" className="font-medium text-oz-text">Playback owner</h2>
            <p className="text-xs text-oz-muted">
              Explicit controls request playback; confirmed state comes only from bound player events and the controller lease.
            </p>
          </div>
          <div className="text-right text-xs text-oz-muted">
            <div
              ref={playbackStatusRef}
              role="status"
              aria-live="polite"
              aria-label="Playback status"
              className="text-sm text-oz-text"
            >
              State: {confirmedStateLabel}{pendingLabel ? ` · pending ${pendingLabel}` : ''}
            </div>
            <div>Core: {coreSourceLabel}</div>
          </div>
        </div>

        {coreStatus === 'error' && (
          <div role="alert" className="flex flex-wrap items-start justify-between gap-3 rounded-md border border-red-800 bg-red-950/30 p-3 text-sm text-red-200">
            <p className="min-w-0 flex-1">{coreError ?? 'Playback is unavailable because the media-intent WASM core could not be loaded. Press Retry core or reload this page.'}</p>
            <button
              type="button"
              onClick={retryPlaybackCore}
              className="shrink-0 rounded-md border border-red-500 px-3 py-1.5 text-sm text-red-200 hover:bg-red-950 disabled:opacity-40"
            >Retry core</button>
          </div>
        )}
        {coreStatus === 'loading' && (
          <p className="text-xs text-oz-muted">Loading the Rust WASM playback core from {mediaIntentWasmUrl()}…</p>
        )}

        <div className="flex flex-wrap items-end gap-3">
          <label className="flex min-w-56 flex-1 flex-col gap-1 text-sm text-oz-muted">
            Audio destination
            <select
              aria-label="Audio destination"
              disabled={!destinationSupported || busy}
              value={selectedDestinationId}
              onChange={event => void handleDestinationChange(event.target.value)}
              className="rounded-md border border-zinc-700 bg-zinc-900 px-3 py-2 text-oz-text disabled:opacity-50"
            >
              {selectedDestinationId === '' && (
                <option value="" disabled>Select audio output…</option>
              )}
              <option value="default">System default</option>
              {destinationOptions.map(destination => (
                <option key={destination.id} value={destination.id}>{destination.label}</option>
              ))}
              {selectedDestinationMissing && (
                <option value={selectedDestinationId}>
                  {selectedDestinationId} (currently unavailable)
                </option>
              )}
            </select>
            {!destinationSupported && (
              <span className="text-xs text-oz-muted">
                Output selection is not supported by this browser; using the system default destination.
              </span>
            )}
          </label>
          <div className="flex flex-wrap gap-2">
            <button
              type="button" disabled={!activeLease || busy || playbackSnapshot.state === 2}
              onClick={() => void handlePlayControl()}
              className="rounded-md bg-emerald-500 px-4 py-2 font-medium text-zinc-950 disabled:opacity-40"
            >Play</button>
            <button
              type="button" disabled={!activeLease || busy || playbackSnapshot.state === 3}
              onClick={handlePauseControl}
              className="rounded-md border border-zinc-700 px-4 py-2 text-sm text-zinc-200 disabled:opacity-40"
            >Pause</button>
            <button
              ref={playbackStopButtonRef}
              type="button"
              disabled={!binding}
              onClick={() => void handleStopControl()}
              className="rounded-md border border-red-500 px-4 py-2 text-sm text-red-300 disabled:opacity-40"
            >Stop</button>
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-3">
          <label className="flex min-w-64 flex-1 flex-col gap-1 text-sm text-oz-muted">
            Seek position ({formatPlaybackTime(displayedSeek)})
            <input
              type="range"
              aria-label="Seek position"
              min={0}
              max={seekMax}
              step={0.1}
              value={displayedSeek}
              disabled={!activeLease || busy || !(playbackDuration > 0)}
              onChange={event => setSeekPosition(Number(event.target.value))}
              className="w-full"
            />
          </label>
          <span className="text-xs text-oz-muted">
            {formatPlaybackTime(playbackPosition)} / {formatPlaybackTime(playbackDuration)}
          </span>
          <button
            type="button"
            disabled={!activeLease || busy || !(playbackDuration > 0)}
            onClick={handleSeekControl}
            className="rounded-md border border-zinc-700 px-4 py-2 text-sm text-zinc-200 disabled:opacity-40"
          >Seek</button>
        </div>

        {binding && (
          <p className="text-xs text-oz-muted">
            Owner {binding.ownerId} · binding generation {binding.generation} · encoder {binding.encoderId} · destination {binding.destinationId}
            {playbackSnapshot.serviceState ? ` · controller state ${playbackSnapshot.serviceState}` : ''}
          </p>
        )}
      </section>

      <div className="overflow-hidden rounded-lg border border-zinc-800 bg-black">
        <video
          ref={videoRef} playsInline className="aspect-video w-full" aria-label="Media playback"
          onPlaying={event => {
            if (!revealPlayer.current) return
            revealPlayer.current = false
            event.currentTarget.scrollIntoView({ block: 'nearest' })
          }}
          onTimeUpdate={onVideoTimeUpdate}
          onLoadedMetadata={syncPlaybackClock}
          onDurationChange={syncPlaybackClock}
          onPause={() => void saveProgress(true)}
          onEnded={() => void saveProgress(true)}
        />
      </div>
      {session && (
        <p className="text-xs text-oz-muted">
          Session expires {new Date(session.expires_at).toLocaleString()}. Available heights: {session.variants.map(variant => `${variant.height}p`).join(', ')}.
          Playback requires a read and write scoped account; the server rechecks the viewer grant while serving segments.
          {session.audio_language ? ` Audio: ${session.audio_language}.` : ''}
          {session.subtitle_language ? ` Burned-in subtitles: ${session.subtitle_language} (${session.subtitle_kind}).` : ''}
        </p>
      )}
    </section>
  )
}
