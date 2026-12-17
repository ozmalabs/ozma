import { useEffect, useRef, useState, type FormEvent } from 'react'
import type Hls from 'hls.js'
import { apiFetch } from '../api/client'
import { getToken } from '../auth/tokenStorage'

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

interface HlsSessionResponse {
  session_id: string
  master_url: string
  expires_at: string
  variants: Array<{ name: string; height: number }>
  audio_stream_index: number | null
  audio_language: string | null
  subtitle_stream_index: number | null
  subtitle_language: string | null
  subtitle_kind: string | null
}

interface PlaybackProgress {
  position_ms: number
  duration_ms: number | null
  watched: boolean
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
    <div ref={containerRef} className={props.className}>
      {url && <img src={url} alt={props.alt} className="h-full max-h-full w-full max-w-full rounded object-cover" />}
    </div>
  )
}

export default function MediaPage() {
  const [query, setQuery] = useState('')
  const [tmdbId, setTmdbId] = useState('')
  const [watchTitle, setWatchTitle] = useState('')
  const [items, setItems] = useState<CatalogItem[]>([])
  const [catalogQuery, setCatalogQuery] = useState('')
  const [catalogCursor, setCatalogCursor] = useState<string | null>(null)
  const [seerrItems, setSeerrItems] = useState<SeerrDiscoveryItem[]>([])
  const [seerrMessage, setSeerrMessage] = useState('Search Seerr separately for movie works outside this catalog.')
  const [watchlist, setWatchlist] = useState<WatchlistEntry[]>([])
  const [collections, setCollections] = useState<CatalogCollection[]>([])
  const [selectedCollection, setSelectedCollection] = useState<CollectionMembersResponse['collection'] | null>(null)
  const [busy, setBusy] = useState(false)
  const [metadataEditor, setMetadataEditor] = useState<MetadataEditorState | null>(null)
  const [identityCandidates, setIdentityCandidates] = useState<IdentityCandidateResponse | null>(null)
  const [identityCandidateKey, setIdentityCandidateKey] = useState<string | null>(null)
  const [message, setMessage] = useState('Search your indexed media catalog to find playable items.')
  const [session, setSession] = useState<HlsSessionResponse | null>(null)
  const [directPlaybackOffer, setDirectPlaybackOffer] = useState<SelectionResponse['offer'] | null>(null)
  const [pendingOffer, setPendingOffer] = useState<SelectionResponse['offer'] | null>(null)
  const [directPlaybackEligible, setDirectPlaybackEligible] = useState(false)
  const [directPlaybackMimeType, setDirectPlaybackMimeType] = useState('video/mp4')
  const [audioTracks, setAudioTracks] = useState<AudioTrackChoice[]>([])
  const [selectedAudioStreamIndex, setSelectedAudioStreamIndex] = useState<number | null>(null)
  const [subtitleTracks, setSubtitleTracks] = useState<SubtitleTrackChoice[]>([])
  const [selectedSubtitleStreamIndex, setSelectedSubtitleStreamIndex] = useState<number | null>(null)
  const [resumePositionMs, setResumePositionMs] = useState(0)
  const videoRef = useRef<HTMLVideoElement>(null)
  const hlsRef = useRef<Hls | null>(null)
  const hlsSessionIdRef = useRef<string | null>(null)
  const directOfferRef = useRef<SelectionResponse['offer'] | null>(null)
  const lastProgressWriteAtRef = useRef(0)
  const progressWriteInFlightRef = useRef(false)
  const lastAcknowledgedProgressRef = useRef<string | null>(null)

  useEffect(() => () => {
    hlsRef.current?.destroy()
    hlsRef.current = null
    const sessionId = hlsSessionIdRef.current
    hlsSessionIdRef.current = null
    if (sessionId) void closeHlsSession(sessionId).catch(() => {})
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

  async function closeHlsSession(sessionId: string): Promise<void> {
    const response = await apiFetch(
      `/api/v1/media/hls/${encodeURIComponent(sessionId)}`,
      { method: 'DELETE' },
    )
    if (!response.ok) throw await responseError(response)
  }

  async function stopCurrentPlayback(): Promise<boolean> {
    const previousHlsSessionId = session?.session_id ?? hlsSessionIdRef.current
    hlsRef.current?.destroy()
    hlsRef.current = null
    directOfferRef.current = null
    setSession(null)
    setPendingOffer(null)
    setDirectPlaybackEligible(false)
    setDirectPlaybackMimeType('video/mp4')
    setDirectPlaybackOffer(null)
    if (videoRef.current) {
      videoRef.current.pause()
      videoRef.current.removeAttribute('src')
      videoRef.current.load()
    }
    if (!previousHlsSessionId) {
      hlsSessionIdRef.current = null
      return true
    }
    try {
      await closeHlsSession(previousHlsSessionId)
      if (hlsSessionIdRef.current === previousHlsSessionId) hlsSessionIdRef.current = null
      return true
    } catch {
      return false
    }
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
    if (!session && !directPlaybackOffer) return
    const saveBeforeHide = () => { void saveProgress(true, true) }
    const handleVisibility = () => {
      if (document.visibilityState === 'hidden') saveBeforeHide()
    }
    document.addEventListener('visibilitychange', handleVisibility)
    window.addEventListener('pagehide', saveBeforeHide)
    return () => {
      document.removeEventListener('visibilitychange', handleVisibility)
      window.removeEventListener('pagehide', saveBeforeHide)
    }
  }, [session, directPlaybackOffer])

  async function search(event: FormEvent) {
    event.preventDefault()
    const normalized = query.trim()
    if (!normalized) return
    setBusy(true)
    setMessage('Searching the scoped catalog…')
    const priorPlaybackCleaned = await stopCurrentPlayback()
    setResumePositionMs(0)
    setItems([])
    setCatalogQuery(normalized)
    setCatalogCursor(null)
      setSeerrItems([])
      setSeerrMessage('Search Seerr separately for movie works outside this catalog.')
    try {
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
      setMessage(error instanceof Error ? error.message : 'Catalog search failed.')
    } finally {
      setBusy(false)
    }
  }

  async function browseCatalog(cursor?: string, append = false) {
    setBusy(true)
    setMessage(cursor ? 'Loading more catalog items…' : 'Browsing the scoped catalog…')
    let priorPlaybackCleaned = true
    if (!append) {
      priorPlaybackCleaned = await stopCurrentPlayback()
      setResumePositionMs(0)
      setItems([])
    }
    try {
      const suffix = cursor ? `&cursor=${encodeURIComponent(cursor)}` : ''
      const response = await apiFetch(`/api/v1/media/catalog/browse?limit=50${suffix}`)
      if (!response.ok) throw await responseError(response)
      const result = await response.json() as CatalogPageResponse
      setItems(current => append ? [...current, ...result.items] : result.items)
      setCatalogQuery('')
      setCatalogCursor(result.next_cursor)
      setMessage(result.items.length
        ? `${result.items.length} catalog item(s)${append ? ' more' : ''}.`
        : append ? 'No more catalog items.' : 'No catalog items.')
      if (!priorPlaybackCleaned) setMessage('Previous playback storage will expire automatically.')
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Catalog browse failed.')
    } finally {
      setBusy(false)
    }
  }

  async function loadNextCatalogPage() {
    if (!catalogCursor) return
    if (!catalogQuery) {
      await browseCatalog(catalogCursor, true)
      return
    }
    setBusy(true)
    setMessage('Loading more catalog items…')
    try {
      const response = await apiFetch(
        `/api/v1/media/catalog/search?q=${encodeURIComponent(catalogQuery)}&limit=50&cursor=${encodeURIComponent(catalogCursor)}`,
      )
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

  async function play(item: CatalogItem) {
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
      const browserSupportsDirectMime = document.createElement('video').canPlayType(directMimeType) !== ''
      const directEligible = (trackResult.container ?? '').split(',').some(value => value.trim() === 'mp4')
        && (trackResult.video_codec === 'h264' || av1DirectProfile)
        && choices.length <= 1 && choices.every(track => track.codec === 'aac')
        && subtitleChoices.length === 0
        && browserSupportsDirectMime
      setDirectPlaybackEligible(directEligible)
      setDirectPlaybackMimeType(directMimeType)
      const progressResponse = await apiFetch(
        `/api/v1/media/progress?work_id=${encodeURIComponent(selection.offer.work_id)}&edition_id=${encodeURIComponent(selection.offer.edition_id)}&provider_item_id=${encodeURIComponent(selection.offer.provider_item_id)}`,
      )
      if (!progressResponse.ok) throw await responseError(progressResponse)
      const progressResult = await progressResponse.json() as {
        progress: PlaybackProgress | null; provider_progress: PlaybackProgress | null
      }
      const resumeProgress = progressResult.progress ?? progressResult.provider_progress
      setPendingOffer(selection.offer)
      setResumePositionMs(
        resumeProgress && !resumeProgress.watched ? resumeProgress.position_ms : 0,
      )
      setAudioTracks(choices)
      setSelectedAudioStreamIndex(choices.find(track => track.default)?.stream_index ?? choices[0]?.stream_index ?? null)
      setSubtitleTracks(subtitleChoices)
      setSelectedSubtitleStreamIndex(
        subtitleChoices.find(track => track.hls_burn_in_supported && track.forced)?.stream_index
        ?? subtitleChoices.find(track => track.hls_burn_in_supported && track.role === 'main')?.stream_index
        ?? null,
      )
      const resume = progressResult.progress && !progressResult.progress.watched
        ? ` Resume from ${Math.floor(progressResult.progress.position_ms / 1000)} seconds.`
        : ''
      setMessage(
        `Ready to play ${item.title}; choose audio and optional subtitles.${resume}`
        + (priorPlaybackCleaned ? '' : ' The previous playback session will expire automatically.'),
      )
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Could not start playback.')
    } finally {
      setBusy(false)
    }
  }

  async function startPlayback() {
    if (!pendingOffer) return
    setBusy(true)
    setMessage(directPlaybackEligible
      ? 'Opening the original file for direct playback…'
      : 'Preparing the selected tracks and HLS ladder…')
    try {
      const video = videoRef.current
      if (!video) throw new Error('Video element is unavailable.')
      const replacingPlayback = session !== null || directPlaybackOffer !== null
      const priorHlsSessionId = session?.session_id ?? hlsSessionIdRef.current
      const nativeMp4Playback = directPlaybackEligible && selectedSubtitleStreamIndex === null
        && selectedAudioStreamIndex === (audioTracks[0]?.stream_index ?? null)
        && video.canPlayType(directPlaybackMimeType) !== ''
      if (nativeMp4Playback) {
        const ticketResponse = await apiFetch(
          `/api/v1/media/offers/${encodeURIComponent(pendingOffer.offer_id)}/content-ticket`,
          { method: 'POST' },
        )
        if (!ticketResponse.ok) throw await responseError(ticketResponse)
        const ticket = await ticketResponse.json() as { content_url: string; expires_in: number }
        if (!ticket.content_url.startsWith('/api/v1/media/offers/')) {
          throw new Error('The direct-play ticket returned an invalid media path.')
        }
        hlsRef.current?.destroy()
        hlsRef.current = null
        setSession(null)
        setDirectPlaybackOffer(pendingOffer)
        directOfferRef.current = pendingOffer
        const metadata = new Promise<void>((resolve, reject) => {
          const timer = window.setTimeout(() => reject(new Error('Direct media metadata timed out.')), 15_000)
          video.addEventListener('loadedmetadata', () => {
            window.clearTimeout(timer)
            resolve()
          }, { once: true })
          video.addEventListener('error', () => {
            window.clearTimeout(timer)
            reject(new Error('The browser could not open this direct media format.'))
          }, { once: true })
        })
        video.src = ticket.content_url
        video.load()
        await metadata
        if (resumePositionMs > 0) {
          video.currentTime = resumePositionMs / 1000
        }
        void video.play().catch(() => setMessage('Press Play to start direct playback.'))
        let previousSessionCleanupFailed = false
        if (priorHlsSessionId) {
          try {
            await closeHlsSession(priorHlsSessionId)
            if (hlsSessionIdRef.current === priorHlsSessionId) hlsSessionIdRef.current = null
          } catch {
            previousSessionCleanupFailed = true
          }
        }
        setMessage(
          'Playing the original MP4 file directly.'
          + (previousSessionCleanupFailed ? ' The previous HLS session will expire automatically.' : ''),
        )
        return
      }
      const HlsRuntime = (await import('hls.js')).default
      if (!HlsRuntime.isSupported()) {
        throw new Error('This browser does not support Media Source Extensions required for HLS playback.')
      }
      const sessionResponse = await apiFetch(
        `/api/v1/media/offers/${encodeURIComponent(pendingOffer.offer_id)}/hls`,
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            audio_stream_index: selectedAudioStreamIndex,
            subtitle_stream_index: selectedSubtitleStreamIndex,
          }),
        },
      )
      if (!sessionResponse.ok) throw await responseError(sessionResponse)
      const created = await sessionResponse.json() as HlsSessionResponse
      const playbackPosition = replacingPlayback && Number.isFinite(video.currentTime)
        ? video.currentTime
        : resumePositionMs / 1000
      setResumePositionMs(Math.round(playbackPosition * 1000))
      hlsSessionIdRef.current = created.session_id
      setSession(created)
      setDirectPlaybackOffer(null)
      const token = getToken()
      hlsRef.current?.destroy()
      hlsRef.current = null
      video.pause()
      video.removeAttribute('src')
      video.load()
      const hls = new HlsRuntime({
        autoStartLoad: false,
        startPosition: playbackPosition,
        maxBufferLength: 2,
        maxMaxBufferLength: 3,
        maxBufferSize: 256 * 1024,
        backBufferLength: 0,
        xhrSetup(xhr) {
          if (token) xhr.setRequestHeader('Authorization', `Bearer ${token}`)
        },
      })
      hlsRef.current = hls
      directOfferRef.current = null
      let priorSessionToClose = (
        priorHlsSessionId && priorHlsSessionId !== created.session_id
          ? priorHlsSessionId : null
      )
      hls.on(HlsRuntime.Events.ERROR, (_event, data) => {
        const deniedStatus = data.response?.code
        const terminalResponse = deniedStatus === 401 || deniedStatus === 403 || deniedStatus === 404
        if (!data.fatal && !terminalResponse) return
        const failedSessionId = hlsSessionIdRef.current
        const failureMessage = terminalResponse
          ? `HLS playback stopped: media request returned HTTP ${deniedStatus}.`
          : `HLS playback stopped: ${data.details}`
        hlsSessionIdRef.current = null
        if (hlsRef.current === hls) hlsRef.current = null
        hls.destroy()
        if (videoRef.current) {
          videoRef.current.pause()
          videoRef.current.removeAttribute('src')
          videoRef.current.load()
        }
        setSession(null)
        setDirectPlaybackOffer(null)
        directOfferRef.current = null
        const sessionsToClose = [failedSessionId, priorSessionToClose]
          .filter((sessionId, index, sessions): sessionId is string => (
            Boolean(sessionId) && sessions.indexOf(sessionId) === index
          ))
        priorSessionToClose = null
        if (sessionsToClose.length === 0) {
          setMessage(failureMessage)
          return
        }
        void Promise.allSettled(sessionsToClose.map(closeHlsSession)).then(results => {
          const cleanupFailed = results.some(result => result.status === 'rejected')
          setMessage(cleanupFailed
            ? `${failureMessage} The playback session could not be closed and will expire automatically.`
            : failureMessage)
        })
      })
      hls.on(HlsRuntime.Events.FRAG_BUFFERED, () => {
        if (priorSessionToClose) {
          const oldSessionId = priorSessionToClose
          priorSessionToClose = null
          void closeHlsSession(oldSessionId)
            .catch(() => setMessage('Track change is playing; the previous HLS session will expire automatically.'))
        }
      })
      hls.on(HlsRuntime.Events.MANIFEST_PARSED, () => {
        setMessage(`Playing; ${created.variants.length} adaptive rendition(s) available.`)
        if (playbackPosition > 0) video.currentTime = playbackPosition
        hls.startLoad(playbackPosition)
        void video.play().catch(() => setMessage('Press Play to start playback.'))
      })
      hls.loadSource(created.master_url)
      hls.attachMedia(video)
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Could not start playback.')
    } finally {
      setBusy(false)
    }
  }

  async function saveProgress(force: boolean, keepalive = false) {
    const video = videoRef.current
    const directOffer = directOfferRef.current
    if ((!session && !directOffer) || !video || !Number.isFinite(video.duration) || video.duration <= 0
        || !Number.isFinite(video.currentTime) || progressWriteInFlightRef.current) return
    const now = Date.now()
    if (!force && now - lastProgressWriteAtRef.current < 15_000) return
    const positionMs = Math.max(0, Math.floor(video.currentTime * 1000))
    const durationMs = Math.max(1_000, Math.floor(video.duration * 1000))
    const progressKey = `${session?.session_id ?? directOffer?.offer_id}:${positionMs}:${durationMs}`
    if (force && progressKey === lastAcknowledgedProgressRef.current) return
    lastProgressWriteAtRef.current = now
    progressWriteInFlightRef.current = true
    try {
      const response = await apiFetch('/api/v1/media/progress', {
        method: 'POST',
        keepalive,
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          ...(session ? { session_id: session.session_id } : { offer_id: directOffer?.offer_id }),
          position_ms: positionMs,
          duration_ms: durationMs,
        }),
      })
      if (response.ok) lastAcknowledgedProgressRef.current = progressKey
    } catch {
      // Progress is best-effort during teardown; the next playback can resume
      // from the last acknowledged checkpoint.
    } finally {
      progressWriteInFlightRef.current = false
    }
  }

  function onVideoTimeUpdate() {
    void saveProgress(false)
  }

  function onVideoError() {
    if (!directOfferRef.current) return
    void saveProgress(true)
    directOfferRef.current = null
    setDirectPlaybackOffer(null)
    setMessage('Direct media playback stopped because the authorized media request failed.')
  }

  return (
    <section className="mx-auto max-w-5xl space-y-6">
      <header>
        <h1 className="text-2xl font-semibold text-oz-text">Media</h1>
        <p className="mt-2 text-sm text-oz-muted">
          Browse or search this account’s indexed catalog and play a ready, authorized offer directly or through adaptive HLS.
        </p>
      </header>

      <form onSubmit={search} className="flex gap-3">
        <label htmlFor="media-query" className="sr-only">Search media</label>
        <input
          id="media-query" value={query} onChange={event => setQuery(event.target.value)}
          maxLength={200} placeholder="Search title prefix"
          className="min-w-0 flex-1 rounded-md border border-zinc-700 bg-zinc-900 px-3 py-2 text-oz-text"
        />
        <div className="flex gap-2">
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

      <p role="status" aria-live="polite" className="text-sm text-oz-muted">{message}</p>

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
        <ul className="divide-y divide-zinc-800 rounded-md border border-zinc-800">
          {items.map(item => (
            <li key={`${item.provider}:${item.provider_item_id}`} className="flex items-center justify-between gap-4 p-3">
              <div className="min-w-0">
                <MigratedArtwork entityType="item" entityId={item.provider_item_id}
                  alt={`${item.title} artwork`} className="mb-2 h-28 w-20 rounded object-cover" />
                <div className="truncate font-medium text-oz-text">{item.title}{item.release_year ? ` (${item.release_year})` : ''}</div>
                <div className="text-xs text-oz-muted">{item.media_type} · {item.provider} · {item.freshness}</div>
                {item.media_identity && watchlist.some(entry => entry.work_id === item.media_identity?.work_id) && (
                  <div className="text-xs text-emerald-300">Saved work found in this catalog</div>
                )}
              </div>
              <div className="flex shrink-0 gap-2">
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
                  type="button" disabled={busy || item.freshness !== 'fresh'} onClick={() => void play(item)}
                  className="rounded-md border border-emerald-700 px-3 py-1.5 text-sm text-emerald-300 hover:bg-emerald-950 disabled:opacity-40"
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
      {catalogCursor && (
        <button
          type="button" disabled={busy} onClick={() => void loadNextCatalogPage()}
          className="rounded-md border border-zinc-700 px-4 py-2 text-sm text-zinc-200 disabled:opacity-50"
        >Load more</button>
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
        <div className="flex flex-wrap items-end gap-3 rounded-md border border-zinc-800 p-4">
          <label className="flex min-w-56 flex-1 flex-col gap-1 text-sm text-oz-muted">
            Audio track
            <select
              value={selectedAudioStreamIndex ?? ''}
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
          <button type="button" disabled={busy} onClick={() => void startPlayback()} className="rounded-md bg-emerald-500 px-4 py-2 font-medium text-zinc-950 disabled:opacity-50">
            {session ? 'Apply track changes' : 'Start playback'}
          </button>
        </div>
      )}

      <div className="overflow-hidden rounded-lg border border-zinc-800 bg-black">
        <video
          ref={videoRef} controls playsInline className="aspect-video w-full" aria-label="Media playback"
          onTimeUpdate={onVideoTimeUpdate}
          onError={onVideoError}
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
