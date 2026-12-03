import { useEffect, useState, useCallback, useMemo } from 'react'
import { apiFetch } from '../api/client'

const API = '/api/v1'

interface PipeWireNode {
  id: number
  name: string
  nick?: string
  media_class?: string
  volume: number
  mute: boolean
}

interface AudioLink {
  from: string | null
  to: string | null
  link_id: number | null
}

interface VBANNodeInfo {
  node_id: string
  host: string
  port: number | null
  enabled: boolean
}

interface NodeInfo {
  id: string
  host: string
  api_port?: number | string | null
  audio_vban_port?: number | null
}

interface WindowsEndpoint {
  id: string
  name: string
  kind: 'unknown' | 'physical' | 'virtual' | 'network'
  direction: string
  active: boolean
  default_roles?: string[]
  native_channel_configuration?: WindowsNativeChannelConfiguration | null
  shared_mode_mix_format?: WindowsEndpointMixFormat | null
  meter?: WindowsEndpointMeter | null
  capabilities?: { volume?: boolean; mute?: boolean; channel_configuration?: boolean }
}

interface WindowsEndpointMixFormat {
  format_tag: number
  channels: number
  sample_rate_hz: number
  bits_per_sample: number
  block_align: number
  valid_bits_per_sample?: number | null
  channel_mask?: number | null
  sub_format_guid?: string | null
}

interface WindowsEndpointMeter {
  status: 'available' | 'unsupported' | 'unavailable'
  overall_peak?: number | null
  channel_peaks?: number[]
  hardware_meter_supported?: boolean | null
  detail?: string | null
}

interface WindowsNativeChannelConfiguration {
  channel_mask: number
  speakers: string[]
  unknown_bits?: number
}

const WINDOWS_SPEAKER_PRESETS = [
  { id: 'stereo', label: 'Stereo (SPEAKER_STEREO) · 0x3', mask: 0x0003 },
  { id: 'quad', label: 'Quad (SPEAKER_QUAD) · 0x33', mask: 0x0033 },
  { id: '5.1', label: '5.1 (SPEAKER_5POINT1) · 0x3f', mask: 0x003f },
  { id: '5.1-side', label: '5.1 side (SPEAKER_5POINT1_SURROUND) · 0x60f', mask: 0x060f },
  { id: '7.1', label: '7.1 (SPEAKER_7POINT1) · 0x63f', mask: 0x063f },
] as const

const WINDOWS_SPEAKER_BITS = [
  [0x00001, 'Front left'],
  [0x00002, 'Front right'],
  [0x00004, 'Front center'],
  [0x00008, 'Low frequency'],
  [0x00010, 'Back left'],
  [0x00020, 'Back right'],
  [0x00040, 'Front left of center'],
  [0x00080, 'Front right of center'],
  [0x00100, 'Back center'],
  [0x00200, 'Side left'],
  [0x00400, 'Side right'],
  [0x00800, 'Top center'],
  [0x01000, 'Top front left'],
  [0x02000, 'Top front center'],
  [0x04000, 'Top front right'],
  [0x08000, 'Top back left'],
  [0x10000, 'Top back center'],
  [0x20000, 'Top back right'],
] as const

function endpointPeakDbfs(peak: number): string {
  if (peak <= 0) return '−∞ dBFS'
  return `${(20 * Math.log10(peak)).toFixed(1)} dBFS`
}

function speakerNamesForMask(mask: number): string[] {
  return WINDOWS_SPEAKER_BITS.filter(([bit]) => (mask & bit) !== 0).map(([, name]) => name)
}

function speakerPresetForMask(mask: number): string {
  return WINDOWS_SPEAKER_PRESETS.find((preset) => preset.mask === mask)?.id ?? 'custom'
}

interface WindowsStream {
  id: string
  application_id: string
  application_user_model_id?: string | null
  process_id?: number | null
  name: string
  direction: string
  endpoint_id?: string | null
  capabilities?: { volume?: boolean; mute?: boolean }
  runtime?: { status?: string; detail?: string }
}

interface WindowsMediaSession {
  id: string
  application_id?: string | null
  matched_stream_ids?: string[]
  title?: string | null
  artist?: string | null
  album?: string | null
  artwork_available?: boolean
  playback_state?: string
  timeline?: {
    start_ms: number
    end_ms: number
    position_ms: number
    min_seek_ms: number
    max_seek_ms: number
  } | null
  capabilities_available?: boolean
  capabilities?: {
    play?: boolean
    pause?: boolean
    toggle_play_pause?: boolean
    next?: boolean
    previous?: boolean
    seek?: boolean
  }
}

function WindowsMediaArtwork({
  nodeId,
  sessionId,
  available,
  cacheKey,
}: {
  nodeId: string
  sessionId: string
  available: boolean
  cacheKey: string
}) {
  const [src, setSrc] = useState<string | null>(null)

  useEffect(() => {
    if (!available || !nodeId) {
      setSrc(null)
      return
    }
    const abortController = new AbortController()
    let objectUrl: string | null = null
    setSrc(null)
    void (async () => {
      try {
        const response = await apiFetch(`${API}/audio/media/artwork`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ node_id: nodeId, session_id: sessionId }),
          signal: abortController.signal,
        })
        if (!response.ok) return
        const body = await response.json() as {
          available?: boolean
          artwork?: { content_type?: string; data_base64?: string; byte_length?: number }
        }
        const artwork = body.artwork
        if (!body.available || !artwork?.data_base64 || abortController.signal.aborted) return
        if (!['image/jpeg', 'image/png', 'image/webp'].includes(artwork.content_type ?? '')) return
        if (!Number.isInteger(artwork.byte_length) || artwork.byte_length! < 1 || artwork.byte_length! > 256 * 1024) return
        if (artwork.data_base64.length > Math.ceil((256 * 1024) / 3) * 4) return
        const binary = atob(artwork.data_base64)
        if (binary.length !== artwork.byte_length || binary.length > 256 * 1024) return
        const bytes = new Uint8Array(binary.length)
        for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index)
        const image = new Blob([bytes], { type: artwork.content_type })
        if (abortController.signal.aborted) return
        objectUrl = URL.createObjectURL(image)
        setSrc(objectUrl)
      } catch {
        // Artwork is optional and can disappear when a session changes.
      }
    })()
    return () => {
      abortController.abort()
      if (objectUrl) URL.revokeObjectURL(objectUrl)
    }
  }, [available, cacheKey, nodeId, sessionId])

  return src ? (
    <img src={src} alt="" className="h-12 w-12 rounded object-cover bg-white/5" />
  ) : null
}

interface WindowsMediaSeekResult {
  supported: boolean
  accepted: boolean
  requested_position_ms: number
  target_position_ms?: number | null
  detail?: string | null
}

interface WindowsChannelTestStatus {
  test_id: string
  endpoint_id: string
  state: 'starting' | 'running' | 'completed' | 'cancelled' | 'failed' | string
  channel_index?: number | null
  channel_count: number
  channel_name?: string | null
  channels: string[]
  channel_order_qualified: boolean
  detail: string
}

type WindowsAudioGraph = {
  schema_version: number
  backends: Array<{
    id: string
    name: string
    runtime: { status: string; detail?: string | null }
    capabilities: Record<string, boolean>
  }>
  endpoints: WindowsEndpoint[]
  streams: WindowsStream[]
  media_sessions: WindowsMediaSession[]
  routes: Array<{
    id: string
    source_id: string
    destination_id: string
    enabled: boolean
    status: string
    runtime?: { status?: string; detail?: string | null }
  }>
  defaults: {
    policy: 'follow_system' | 'keep_selected_routes'
    system_output_id?: string | null
    system_input_id?: string | null
    selected_output_id?: string | null
    selected_input_id?: string | null
    selected_output_present?: boolean | null
    selected_output_active?: boolean | null
    status: string
  }
  changes?: {
    observed: boolean
    endpoints_added: string[]
    endpoints_removed: string[]
    endpoint_states_changed: string[]
    system_defaults_changed: boolean
    notifications?: {
      status: 'starting' | 'available' | 'unavailable'
      detail?: string | null
      dropped_events: number
      events: Array<{
        kind: string
        endpoint_id?: string | null
        direction?: string | null
        role?: string | null
        active?: boolean | null
      }>
    }
  }
  truncated: boolean
}

interface WindowsAudioGraphResponse {
  ok: boolean
  backend: string
  applies_routes: false
  graph: WindowsAudioGraph
}

interface WindowsAudioControls {
  volume: number
  muted: boolean
}

interface AudioIntentPlumb {
  id: string
  name: string
  kind: 'application' | 'physical_device' | 'virtual_device' | 'network' | 'service' | 'mix_bus'
  direction: 'source' | 'sink' | 'bidirectional'
  matching: {
    application_id?: string | null
    executable_path?: string | null
    media_application_id?: string | null
    device?: { stable_id?: string | null } | null
  }
}

type AudioIntentBusSampleFormat = 'pcm16' | 'pcm24' | 'pcm32' | 'float32'

interface AudioIntentMixBusInput {
  id: string
  source_id: string
  gain_millidb: number
  pan_milli: number
  muted: boolean
  solo: boolean
  phase_invert: boolean
  channel_routing: number[] | null
}

interface AudioIntentMixBus {
  id: string
  output_format: {
    sample_rate_hz: number
    channels: number
    sample_format: AudioIntentBusSampleFormat
  }
  master_gain_millidb: number
  master_muted: boolean
  inputs: AudioIntentMixBusInput[]
}

interface AudioIntentRoute {
  id: string
  source_id: string
  destination_id: string
  enabled: boolean
  experimental_auto_reconcile: boolean
  gain_millidb: number
  muted: boolean
  channel_map: number[] | null
}

interface AudioIntentDocument {
  schema_version: number
  plumbs: AudioIntentPlumb[]
  routes: AudioIntentRoute[]
  mix_buses: AudioIntentMixBus[]
  default_policy: 'follow_system' | 'keep_selected_routes'
  selected_output_id?: string | null
  endpoint_layouts: AudioIntentEndpointLayout[]
}

interface AudioIntentEndpointLayout {
  endpoint_id: string
  channel_mask: number
}

interface WindowsRoutePreflight {
  route_id: string
  source_plumb_id: string
  destination_plumb_id: string
  enabled: boolean
  status: string
  application_id?: string | null
  endpoint_stable_id?: string | null
  application_candidates_observed: number
  endpoint_candidates_observed: number
  stream_id?: string | null
  stream_backend_object_id?: string | null
  process_id?: number | null
  endpoint_id?: string | null
  endpoint_backend_object_id?: string | null
  inventory_truncated: boolean
  experimental_relay_eligibility: 'unavailable' | 'ineligible' | 'eligible'
  experimental_relay_detail: string
  detail: string
}

interface WindowsRoutePreflightResponse {
  ok: boolean
  backend: string
  applies_routes: false
  inventory_truncated: boolean
  preflight: { routes: WindowsRoutePreflight[] }
}

interface WindowsProcessRelay {
  route_id: string
  capture_group_id: string
  verified_application_id?: string | null
  saved_route_id?: string | null
  saved_mix_bus_id?: string | null
  origin: 'manual' | 'automatic'
  gain_millidb: number
  muted: boolean
  channel_map: number[] | null
  target_process_id: number
  endpoint_id: string
  experimental: boolean
  applies_routes: boolean
  duplicate_prevention_guaranteed: boolean
  status: 'experimental_starting' | 'experimental_waiting_for_source_audio' | 'experimental_waiting_for_render' | 'experimental_rendering_unverified' | 'failed' | 'stopped' | string
  input_packets_received?: number
  input_frames_received?: number
  silent_packets_received?: number
  latest_capture_qpc_position_100ns?: number | null
  last_capture_to_submit_us?: number | null
  source_sessions_initial?: number
  source_sessions_tracked?: number
  rendered_frames: number
  queued_output_frames?: number | null
  estimated_output_queue_ms?: number | null
  relay_pcm_peak_dbfs?: number | null
  dropped_frames: number
  fanout_dropped_frames?: number
  source_session_poll_interval_ms: number
  sources?: Array<{
    source_plumb_id: string
    application_id: string
    process_id: number
    sample_rate_hz: number
    channels: number
    channel_mask: number | null
    capture_packets: number
    capture_frames: number
    capture_dropped_frames: number
    estimated_clock_drift_ppm: number | null
    drift_estimator_resets: number
    underrun_frames: number
    late_frames: number
    mute_sessions_initial: number
    mute_sessions_tracked: number
    error: string | null
  }>
  detail?: string | null
  error?: string | null
}

type AudioReconciliationAction = 'would_start' | 'would_stop' | 'would_update_controls' | 'unchanged' | 'blocked'

interface WindowsRouteReconciliationDecision {
  saved_route_id: string
  opted_in: boolean
  action: AudioReconciliationAction
  detail: string
  preflight_status: string | null
  relay_eligibility: string | null
  target_process_id: number | null
  endpoint_id: string | null
  endpoint_backend_object_id: string | null
  associated_relays: Array<{
    relay_id: string
    capture_group_id: string
    saved_route_id: string | null
    origin: 'manual' | 'automatic'
    target_process_id: number
    endpoint_id: string
    verified_application_id: string | null
    gain_millidb: number
    muted: boolean
    channel_map: number[] | null
    status: string
  }>
}

interface WindowsOrphanedRelayDecision {
  saved_route_id: string
  relay_id: string
  capture_group_id: string
  target_process_id: number
  endpoint_id: string
  relay_status: string
  origin: 'manual' | 'automatic'
  action: AudioReconciliationAction
  detail: string
}

interface WindowsMixBusRouteReconciliationPreview {
  saved_route_id: string
  bus_id: string | null
  opted_in: boolean
  eligible: boolean
  action: AudioReconciliationAction
  target_process_id: number | null
  endpoint_id: string | null
  experimental: true
  applies_routes: false
  duplicate_prevention_guaranteed: false
  detail: string
}

interface WindowsRouteReconciliationPreview {
  experimental: true
  automatic_reconciliation_enabled: boolean
  applies_routes: false
  routes: WindowsRouteReconciliationDecision[]
  orphaned_relays: WindowsOrphanedRelayDecision[]
  mix_bus_routes: WindowsMixBusRouteReconciliationPreview[]
}

function windowsRelayStatusLabel(status?: string): string | undefined {
  switch (status) {
    case 'experimental_starting': return 'Starting'
    case 'experimental_waiting_for_source_audio': return 'Waiting for source audio'
    case 'experimental_waiting_for_render': return 'Source received · awaiting render'
    case 'experimental_rendering_unverified': return 'Rendering · unverified'
    case 'failed': return 'Failed'
    case 'stopped': return 'Stopped'
    default: return status
  }
}

function windowsRelayOperatorHints(relay: WindowsProcessRelay): string[] {
  const hints: string[] = []
  switch (relay.status) {
    case 'experimental_starting':
      hints.push('Capture, source mute, or render workers are still initializing. Stop the relay if startup does not finish.')
      break
    case 'experimental_waiting_for_source_audio':
      hints.push('No process-loopback packet has arrived yet. Check that the selected app is playing audio and that its audio session belongs to this process tree.')
      break
    case 'experimental_waiting_for_render':
      hints.push('Capture packets arrived, but no WASAPI frames were submitted. Check endpoint availability and the reported relay error or detail.')
      break
    case 'experimental_rendering_unverified':
      hints.push('WASAPI accepted render buffers. This does not confirm that the endpoint produced audible sound.')
      break
    case 'failed':
      hints.push(relay.error ? `Relay failed: ${relay.error}` : 'The relay failed. Inspect its detail and restart after correcting the reported issue.')
      break
    case 'stopped':
      hints.push('The relay is stopped; no audio is currently being forwarded by this relay.')
      break
  }

  const dropped = (relay.dropped_frames ?? 0) + (relay.fanout_dropped_frames ?? 0)
  if (dropped > 0) {
    hints.push(`${dropped} frames were dropped in the render or source fan-out path. Check whether the endpoint or system is under load.`)
  }
  if (relay.status !== 'stopped') {
    hints.push('Source muting is best effort and duplicate playback can occur; stop the source app or disable its original output if you hear doubled audio.')
  }
  return hints
}

function WindowsRelayOperatorHints({ relay }: { relay: WindowsProcessRelay }) {
  const hints = windowsRelayOperatorHints(relay)
  if (hints.length === 0) return null
  return (
    <ul className="list-disc space-y-1 pl-4 text-xs text-oz-muted" aria-label="Experimental relay diagnostics">
      {hints.map((hint, index) => <li key={`${relay.route_id}-${index}`}>{hint}</li>)}
    </ul>
  )
}

function WindowsRelayPcmPeakMeter({ peakDbfs }: { peakDbfs?: number | null }) {
  const available = typeof peakDbfs === 'number' && Number.isFinite(peakDbfs)
  const level = available ? Math.max(0, Math.min(100, ((peakDbfs + 60) / 60) * 100)) : 0
  return (
    <div className="space-y-1" aria-label="Experimental relay PCM peak meter">
      <div className="flex items-center justify-between gap-2 text-[11px] text-oz-muted">
        <span>Relay PCM peak · 2 s hold</span>
        <span>{available ? `${peakDbfs.toFixed(1)} dBFS` : 'No recent PCM packet'}</span>
      </div>
      <div
        role="meter"
        aria-label="Experimental relay PCM peak in decibels full scale"
        aria-valuemin={-60}
        aria-valuemax={0}
        aria-valuenow={available ? Math.max(-60, peakDbfs) : -60}
        className="h-2 overflow-hidden rounded bg-white/10"
      >
        <div className="h-full rounded bg-emerald-400 transition-[width] duration-150" style={{ width: `${level}%` }} />
      </div>
      <p className="text-[10px] text-oz-muted">Supported PCM samples after route map/gain/mute, before WASAPI conversion/submission. This is not an endpoint or acoustic meter.</p>
    </div>
  )
}

function newAudioIntentId(kind: 'app' | 'device' | 'route' | 'bus' | 'bus-input'): string {
  const random = globalThis.crypto?.randomUUID?.() ??
    `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`
  return `ozma.${kind}.${random.replaceAll('-', '')}`
}

const MIX_BUS_LIMIT = 64
const MIX_BUS_INPUT_LIMIT = 128
const MIX_BUS_TOTAL_INPUT_LIMIT = 1024

function mixBusWouldCycle(
  destinationBusId: string,
  sourceId: string,
  buses: AudioIntentMixBus[],
): boolean {
  const visit = (busId: string, seen: Set<string>): boolean => {
    if (busId === destinationBusId) return true
    if (seen.has(busId)) return false
    seen.add(busId)
    const bus = buses.find((item) => item.id === busId)
    return Boolean(bus?.inputs.some((input) => {
      const nextBus = buses.find((item) => item.id === input.source_id)
      return nextBus ? visit(nextBus.id, seen) : false
    }))
  }
  return visit(sourceId, new Set())
}

function WindowsMixBusEditor({
  document,
  endpoints,
  disabled,
  onSave,
}: {
  document: AudioIntentDocument
  endpoints: WindowsEndpoint[]
  disabled: boolean
  onSave: (document: AudioIntentDocument) => Promise<void>
}) {
  const snapshot = JSON.stringify(document)
  const [draftBuses, setDraftBuses] = useState(document.mix_buses ?? [])
  const [draftPlumbs, setDraftPlumbs] = useState(document.plumbs)
  const [draftRoutes, setDraftRoutes] = useState(document.routes)
  const [newBusName, setNewBusName] = useState('Main Mix')
  const [sourceByBus, setSourceByBus] = useState<Record<string, string>>({})
  const [outputByBus, setOutputByBus] = useState<Record<string, string>>({})
  const [savePending, setSavePending] = useState(false)

  useEffect(() => {
    setDraftBuses(document.mix_buses ?? [])
    setDraftPlumbs(document.plumbs)
    setDraftRoutes(document.routes)
  }, [snapshot])

  const totalInputs = draftBuses.reduce((count, bus) => count + bus.inputs.length, 0)
  const changed = JSON.stringify(draftBuses) !== JSON.stringify(document.mix_buses ?? [])
    || JSON.stringify(draftPlumbs) !== JSON.stringify(document.plumbs)
    || JSON.stringify(draftRoutes) !== JSON.stringify(document.routes)

  const saveDraft = async () => {
    setSavePending(true)
    try {
      await onSave({ ...document, plumbs: draftPlumbs, routes: draftRoutes, mix_buses: draftBuses })
    } finally {
      setSavePending(false)
    }
  }

  const busPlumb = (busId: string) => draftPlumbs.find((plumb) => plumb.id === busId)
  const updateBus = (busId: string, update: (bus: AudioIntentMixBus) => AudioIntentMixBus) => {
    setDraftBuses((buses) => buses.map((bus) => bus.id === busId ? update(bus) : bus))
  }
  const updateBusInput = (
    busId: string,
    inputId: string,
    update: (input: AudioIntentMixBusInput) => AudioIntentMixBusInput,
  ) => updateBus(busId, (bus) => ({
    ...bus,
    inputs: bus.inputs.map((input) => input.id === inputId ? update(input) : input),
  }))

  const addBus = () => {
    const name = newBusName.trim().slice(0, 256)
    if (!name || draftBuses.length >= MIX_BUS_LIMIT) return
    const id = newAudioIntentId('bus')
    setDraftPlumbs((plumbs) => [...plumbs, {
      id,
      name,
      kind: 'mix_bus',
      direction: 'bidirectional',
      matching: {},
    }])
    setDraftBuses((buses) => [...buses, {
      id,
      output_format: { sample_rate_hz: 48000, channels: 2, sample_format: 'float32' },
      master_gain_millidb: 0,
      master_muted: false,
      inputs: [],
    }])
    setNewBusName('')
  }

  const removeBus = (busId: string) => {
    setDraftBuses((buses) => buses
      .filter((bus) => bus.id !== busId)
      .map((bus) => ({
        ...bus,
        inputs: bus.inputs.filter((input) => input.source_id !== busId),
      })))
    setDraftPlumbs((plumbs) => plumbs.filter((plumb) => plumb.id !== busId))
    setDraftRoutes((routes) => routes.filter((route) => route.source_id !== busId && route.destination_id !== busId))
  }

  const addInput = (busId: string) => {
    const sourceId = sourceByBus[busId]
    const bus = draftBuses.find((item) => item.id === busId)
    const source = draftPlumbs.find((plumb) => plumb.id === sourceId)
    if (!bus || !source || totalInputs >= MIX_BUS_TOTAL_INPUT_LIMIT || bus.inputs.length >= MIX_BUS_INPUT_LIMIT) return
    const isSource = source.direction === 'source' || source.direction === 'bidirectional'
    if (!isSource || (source.kind === 'mix_bus' && mixBusWouldCycle(busId, sourceId, draftBuses))) return
    updateBus(busId, (current) => ({
      ...current,
      inputs: [...current.inputs, {
        id: newAudioIntentId('bus-input'),
        source_id: sourceId,
        gain_millidb: 0,
        pan_milli: 0,
        muted: false,
        solo: false,
        phase_invert: false,
        channel_routing: null,
      }],
    }))
  }

  const addBusOutputRoute = (busId: string) => {
    const endpoint = endpoints.find((item) => item.id === outputByBus[busId])
    if (!endpoint || draftRoutes.some((route) => route.source_id === busId && draftPlumbs.some((plumb) =>
      plumb.id === route.destination_id && plumb.matching.device?.stable_id === endpoint.id
    ))) return
    const kind: AudioIntentPlumb['kind'] = endpoint.kind === 'virtual'
      ? 'virtual_device'
      : endpoint.kind === 'network' ? 'network' : 'physical_device'
    const endpointPlumb = draftPlumbs.find((plumb) =>
      plumb.kind === kind && plumb.matching.device?.stable_id === endpoint.id
    ) ?? {
      id: newAudioIntentId('device'),
      name: endpoint.name,
      kind,
      direction: 'sink' as const,
      matching: { device: { stable_id: endpoint.id } },
    }
    setDraftPlumbs((plumbs) => plumbs.some((plumb) => plumb.id === endpointPlumb.id)
      ? plumbs
      : [...plumbs, endpointPlumb])
    setDraftRoutes((routes) => [...routes, {
      id: newAudioIntentId('route'),
      source_id: busId,
      destination_id: endpointPlumb.id,
      enabled: true,
      experimental_auto_reconcile: false,
      gain_millidb: 0,
      muted: false,
      channel_map: null,
    }])
  }

  const sourceCandidates = draftPlumbs.filter((plumb) =>
    plumb.direction === 'source' || plumb.direction === 'bidirectional' || plumb.kind === 'mix_bus'
  )

  return (
    <div className="rounded bg-black/10 p-3 space-y-3">
      <div>
        <h4 className="text-sm font-medium text-oz-text">Mix buses · saved intent</h4>
        <p className="mt-1 text-xs text-oz-muted">
          Bus formats and input controls are persisted on this node. Windows can use a supported saved bus in an explicitly started experimental relay; saved routes are not automatically applied and duplicate-free playback is not guaranteed.
        </p>
      </div>
      <div className="flex flex-wrap items-end gap-2">
        <label className="flex min-w-48 flex-1 flex-col gap-1 text-xs text-oz-muted">
          New bus name
          <input
            value={newBusName}
            maxLength={256}
            onChange={(event) => setNewBusName(event.target.value)}
            disabled={disabled || savePending || draftBuses.length >= MIX_BUS_LIMIT}
            className="rounded bg-white/10 px-2 py-2 text-sm text-oz-text disabled:opacity-50"
          />
        </label>
        <button
          type="button"
          onClick={addBus}
          disabled={disabled || savePending || !newBusName.trim() || draftBuses.length >= MIX_BUS_LIMIT}
          className="rounded bg-white/10 px-3 py-2 text-sm text-oz-text hover:bg-white/20 disabled:opacity-40"
        >Add bus</button>
        <span className="text-xs text-oz-muted">{draftBuses.length}/{MIX_BUS_LIMIT} buses · {totalInputs}/{MIX_BUS_TOTAL_INPUT_LIMIT} inputs</span>
      </div>

      {draftBuses.map((bus) => {
        const plumb = busPlumb(bus.id)
        const routeTarget = outputByBus[bus.id] ?? ''
        return (
          <section key={bus.id} className="rounded border border-white/10 bg-black/10 p-3 space-y-3">
            <div className="flex flex-wrap items-end gap-2">
              <label className="flex min-w-48 flex-1 flex-col gap-1 text-xs text-oz-muted">
                Bus name
                <input
                  value={plumb?.name ?? ''}
                  maxLength={256}
                  onChange={(event) => setDraftPlumbs((plumbs) => plumbs.map((item) => item.id === bus.id
                    ? { ...item, name: event.target.value }
                    : item))}
                  disabled={disabled || savePending}
                  className="rounded bg-white/10 px-2 py-2 text-sm text-oz-text disabled:opacity-50"
                />
              </label>
              <button
                type="button"
                onClick={() => removeBus(bus.id)}
                disabled={disabled || savePending}
                className="rounded bg-red-900/30 px-3 py-2 text-xs text-red-100 hover:bg-red-900/50 disabled:opacity-40"
              >Remove bus</button>
            </div>

            <div className="grid gap-2 sm:grid-cols-3">
              <label className="flex flex-col gap-1 text-xs text-oz-muted">
                Output sample rate
                <input
                  type="number"
                  min={8000}
                  max={192000}
                  step={1}
                  value={bus.output_format.sample_rate_hz}
                  onChange={(event) => {
                    const sampleRate = Number(event.target.value)
                    if (Number.isInteger(sampleRate) && sampleRate >= 8000 && sampleRate <= 192000) {
                      updateBus(bus.id, (current) => ({
                        ...current,
                        output_format: { ...current.output_format, sample_rate_hz: sampleRate },
                      }))
                    }
                  }}
                  disabled={disabled || savePending}
                  className="rounded bg-white/10 px-2 py-2 text-sm text-oz-text disabled:opacity-50"
                />
              </label>
              <label className="flex flex-col gap-1 text-xs text-oz-muted">
                Output channels
                <select
                  value={bus.output_format.channels}
                  onChange={(event) => {
                    const channels = Number(event.target.value)
                    updateBus(bus.id, (current) => ({
                      ...current,
                      output_format: { ...current.output_format, channels },
                      inputs: current.inputs.map((input) => input.channel_routing
                        ? { ...input, channel_routing: Array.from({ length: channels }, (_, index) => input.channel_routing?.[index] ?? Math.min(index, 7)) }
                        : input),
                    }))
                  }}
                  disabled={disabled || savePending}
                  className="rounded bg-white/10 px-2 py-2 text-sm text-oz-text disabled:opacity-50"
                >{Array.from({ length: 8 }, (_, index) => index + 1).map((channels) => <option key={channels} value={channels}>{channels} channels</option>)}</select>
              </label>
              <label className="flex flex-col gap-1 text-xs text-oz-muted">
                Sample format
                <select
                  value={bus.output_format.sample_format}
                  onChange={(event) => updateBus(bus.id, (current) => ({
                    ...current,
                    output_format: { ...current.output_format, sample_format: event.target.value as AudioIntentBusSampleFormat },
                  }))}
                  disabled={disabled || savePending}
                  className="rounded bg-white/10 px-2 py-2 text-sm text-oz-text disabled:opacity-50"
                >
                  <option value="pcm16">PCM 16-bit</option>
                  <option value="pcm24">PCM 24-bit</option>
                  <option value="pcm32">PCM 32-bit</option>
                  <option value="float32">IEEE float 32-bit</option>
                </select>
              </label>
            </div>

            <div className="flex flex-wrap items-center gap-3">
              <label className="flex min-w-64 flex-1 items-center gap-3 text-xs text-oz-muted">
                <span className="w-28 shrink-0">Master {(bus.master_gain_millidb / 1000).toFixed(1)} dB</span>
                <input
                  type="range" min={-60000} max={12000} step={500}
                  value={bus.master_gain_millidb}
                  onChange={(event) => updateBus(bus.id, (current) => ({ ...current, master_gain_millidb: Number(event.target.value) }))}
                  disabled={disabled || savePending}
                  className="flex-1"
                  aria-label={`Mix bus ${plumb?.name ?? bus.id} master gain`}
                />
              </label>
              <label className="flex items-center gap-2 text-xs text-oz-muted">
                <input type="checkbox" checked={bus.master_muted} onChange={(event) => updateBus(bus.id, (current) => ({ ...current, master_muted: event.target.checked }))} disabled={disabled || savePending} />
                Master mute
              </label>
            </div>

            <div className="rounded border border-white/5 p-2 space-y-2">
              <div className="flex flex-wrap items-end gap-2">
                <label className="flex min-w-48 flex-1 flex-col gap-1 text-xs text-oz-muted">
                  Add source input
                  <select
                    value={sourceByBus[bus.id] ?? ''}
                    onChange={(event) => setSourceByBus((current) => ({ ...current, [bus.id]: event.target.value }))}
                    disabled={disabled || savePending || totalInputs >= MIX_BUS_TOTAL_INPUT_LIMIT || bus.inputs.length >= MIX_BUS_INPUT_LIMIT}
                    className="rounded bg-white/10 px-2 py-2 text-sm text-oz-text disabled:opacity-50"
                  >
                    <option value="">Select an application, input, or mix bus</option>
                    {sourceCandidates.filter((source) => source.id !== bus.id && source.kind !== 'service').map((source) => (
                      <option key={source.id} value={source.id} disabled={source.kind === 'mix_bus' && mixBusWouldCycle(bus.id, source.id, draftBuses)}>
                        {source.name}{source.kind === 'mix_bus' ? ' · bus output' : ` · ${source.kind}`}
                      </option>
                    ))}
                  </select>
                </label>
                <button
                  type="button"
                  onClick={() => addInput(bus.id)}
                  disabled={disabled || savePending || !sourceByBus[bus.id] || totalInputs >= MIX_BUS_TOTAL_INPUT_LIMIT || bus.inputs.length >= MIX_BUS_INPUT_LIMIT}
                  className="rounded bg-white/10 px-3 py-2 text-sm text-oz-text hover:bg-white/20 disabled:opacity-40"
                >Add input</button>
                <span className="text-xs text-oz-muted">{bus.inputs.length}/{MIX_BUS_INPUT_LIMIT} inputs</span>
              </div>
              {bus.inputs.length === 0 && <p className="text-xs text-oz-muted">No bus inputs saved.</p>}
              {bus.inputs.map((input) => {
                const source = draftPlumbs.find((item) => item.id === input.source_id)
                return (
                  <div key={input.id} className="rounded bg-black/20 p-2 space-y-2">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span className="text-xs text-oz-text">{source?.name ?? input.source_id}</span>
                      <button type="button" onClick={() => updateBus(bus.id, (current) => ({ ...current, inputs: current.inputs.filter((item) => item.id !== input.id) }))} disabled={disabled || savePending} className="rounded bg-white/10 px-2 py-1 text-[11px] text-oz-text hover:bg-white/20 disabled:opacity-40">Remove input</button>
                    </div>
                    <div className="grid gap-2 sm:grid-cols-2">
                      <label className="flex items-center gap-2 text-xs text-oz-muted">
                        <span className="w-24 shrink-0">Gain {(input.gain_millidb / 1000).toFixed(1)} dB</span>
                        <input type="range" min={-60000} max={12000} step={500} value={input.gain_millidb} onChange={(event) => updateBusInput(bus.id, input.id, (current) => ({ ...current, gain_millidb: Number(event.target.value) }))} disabled={disabled || savePending} className="flex-1" aria-label={`${source?.name ?? 'Bus input'} gain`} />
                      </label>
                      <label className="flex items-center gap-2 text-xs text-oz-muted">
                        <span className="w-24 shrink-0">Pan {(input.pan_milli / 1000).toFixed(2)}</span>
                        <input type="range" min={-1000} max={1000} step={25} value={input.pan_milli} onChange={(event) => updateBusInput(bus.id, input.id, (current) => ({ ...current, pan_milli: Number(event.target.value) }))} disabled={disabled || savePending} className="flex-1" aria-label={`${source?.name ?? 'Bus input'} pan`} />
                      </label>
                    </div>
                    <div className="flex flex-wrap gap-x-4 gap-y-2">
                      {([
                        ['muted', 'Mute input'],
                        ['solo', 'Solo input'],
                        ['phase_invert', 'Invert phase'],
                      ] as const).map(([key, label]) => (
                        <label key={key} className="flex items-center gap-2 text-xs text-oz-muted">
                          <input type="checkbox" checked={input[key]} onChange={(event) => updateBusInput(bus.id, input.id, (current) => ({ ...current, [key]: event.target.checked }))} disabled={disabled || savePending} />{label}
                        </label>
                      ))}
                      <label className="flex items-center gap-2 text-xs text-oz-muted">
                        <input
                          type="checkbox"
                          checked={Boolean(input.channel_routing)}
                          onChange={(event) => updateBusInput(bus.id, input.id, (current) => ({
                            ...current,
                            channel_routing: event.target.checked
                              ? Array.from({ length: bus.output_format.channels }, (_, index) => Math.min(index, 7))
                              : null,
                          }))}
                          disabled={disabled || savePending}
                        />
                        Explicit source channel routing
                      </label>
                    </div>
                    {input.channel_routing && (
                      <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
                        {input.channel_routing.map((sourceChannel, outputChannel) => (
                          <label key={outputChannel} className="flex flex-col gap-1 text-[11px] text-oz-muted">
                            Output channel {outputChannel + 1} source
                            <select
                              value={sourceChannel}
                              onChange={(event) => updateBusInput(bus.id, input.id, (current) => ({
                                ...current,
                                channel_routing: current.channel_routing?.map((channel, index) => index === outputChannel ? Number(event.target.value) : channel) ?? null,
                              }))}
                              disabled={disabled || savePending}
                              className="rounded bg-white/10 px-2 py-1 text-xs text-oz-text disabled:opacity-50"
                            >{Array.from({ length: 8 }, (_, index) => index).map((channel) => <option key={channel} value={channel}>Source {channel + 1}</option>)}</select>
                          </label>
                        ))}
                      </div>
                    )}
                  </div>
                )
              })}
            </div>

            <div className="flex flex-wrap items-end gap-2">
              <label className="flex min-w-48 flex-1 flex-col gap-1 text-xs text-oz-muted">
                Route bus output to endpoint
                <select value={routeTarget} onChange={(event) => setOutputByBus((current) => ({ ...current, [bus.id]: event.target.value }))} disabled={disabled || savePending} className="rounded bg-white/10 px-2 py-2 text-sm text-oz-text disabled:opacity-50">
                  <option value="">Select an output endpoint</option>
                  {endpoints.map((endpoint) => <option key={endpoint.id} value={endpoint.id}>{endpoint.name}</option>)}
                </select>
              </label>
              <button type="button" onClick={() => addBusOutputRoute(bus.id)} disabled={disabled || savePending || !routeTarget || draftRoutes.length >= 2048} className="rounded bg-white/10 px-3 py-2 text-sm text-oz-text hover:bg-white/20 disabled:opacity-40">Add saved output route</button>
            </div>
          </section>
        )
      })}

      {draftBuses.length === 0 && <p className="text-xs text-oz-muted">No saved mix buses.</p>}
      <div className="flex flex-wrap items-center gap-3">
        <button type="button" onClick={() => void saveDraft()} disabled={disabled || savePending || !changed} className="rounded bg-amber-500/20 px-3 py-2 text-sm text-amber-100 hover:bg-amber-500/30 disabled:opacity-40">
          {savePending ? 'Saving mix-bus intent…' : 'Save mix-bus intent'}
        </button>
        <span className="text-xs text-oz-muted">Saving records bus and output intent. Start an eligible experimental relay separately; it does not apply normal route policy or guarantee duplicate-free playback.</span>
      </div>
    </div>
  )
}

function windowsExecutableApplicationId(input: string): { applicationId?: string; error?: string } {
  const path = input.trim().replaceAll('/', '\\').toLowerCase()
  if (!path) return { error: 'Enter a full Windows executable path.' }
  if (/\p{Cc}/u.test(path)) return { error: 'The executable path cannot contain control characters.' }
  if (new TextEncoder().encode(path).length > 508) {
    return { error: 'The path is too long for a stable executable identity (maximum 508 UTF-8 bytes).' }
  }
  if (!path.endsWith('.exe')) return { error: 'The full executable path must end in .exe.' }

  let components: string[]
  if (/^[a-zA-Z]:\\/.test(path)) {
    components = path.slice(3).split('\\')
  } else if (path.startsWith('\\\\')) {
    components = path.slice(2).split('\\')
    if (components.length < 3) {
      return { error: 'Use a full UNC path including server, share, and executable.' }
    }
  } else {
    return { error: 'Use an absolute drive path (for example C:\\Apps\\Player\\player.exe) or full UNC path.' }
  }
  if (components.length === 0 || components.some((component) =>
    !component
    || component === '.'
    || component === '..'
    || /[<>:"|?*]/.test(component)
    || /[. ]$/.test(component)
  )) {
    return { error: 'The path must use valid Windows components without empty, . or .. parts, invalid characters, or trailing dots/spaces.' }
  }
  return { applicationId: `exe:${path}` }
}

async function windowsAudioJson<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await apiFetch(`${API}${path}`, init)
  if (!response.ok) {
    let reason = `Request failed (${response.status})`
    try {
      const body = await response.json()
      reason = body.error ?? body.message ?? body.detail ?? body.reason ?? reason
    } catch {
      // Keep the status-based message for non-JSON errors.
    }
    throw new Error(reason)
  }
  return response.json()
}

function WindowsVolumeControls({
  nodeId,
  id,
  title,
  kind,
  canVolume,
  canMute,
  lazy = false,
}: {
  nodeId: string
  id: string
  title: string
  kind: 'endpoint' | 'stream'
  canVolume: boolean
  canMute: boolean
  lazy?: boolean
}) {
  const [controls, setControls] = useState<WindowsAudioControls | null>(null)
  const [draftVolume, setDraftVolume] = useState(0)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [expanded, setExpanded] = useState(!lazy)
  const field = kind === 'endpoint' ? 'endpoint_id' : 'stream_id'
  const path = kind === 'endpoint' ? '/audio/endpoints/controls' : '/audio/streams/controls'

  const read = useCallback(async () => {
    try {
      const query = new URLSearchParams({ node_id: nodeId, [field]: id })
      const data = await windowsAudioJson<WindowsAudioControls>(`${path}?${query}`)
      setControls(data)
      setDraftVolume(data.volume)
      setError(null)
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Could not read controls')
    }
  }, [field, id, nodeId, path])

  useEffect(() => {
    if (expanded) void read()
  }, [expanded, read])

  const write = async (update: Partial<WindowsAudioControls>) => {
    setBusy(true)
    try {
      const data = await windowsAudioJson<WindowsAudioControls>(path, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ node_id: nodeId, [field]: id, ...update }),
      })
      setControls(data)
      setDraftVolume(data.volume)
      setError(null)
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Could not update controls')
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="mt-3 border-t border-white/5 pt-3 space-y-2">
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs text-oz-muted">{title}</span>
        {lazy && (
          <button
            onClick={() => setExpanded((value) => !value)}
            className="px-2 py-1 rounded bg-white/10 hover:bg-white/20 text-xs text-oz-text"
          >
            {expanded ? 'Hide controls' : 'Show controls'}
          </button>
        )}
        {expanded && canMute && controls && (
          <button
            disabled={busy}
            onClick={() => void write({ muted: !controls.muted })}
            className="px-2 py-1 rounded bg-white/10 hover:bg-white/20 disabled:opacity-40 text-xs text-oz-text"
          >
            {controls.muted ? 'Unmute' : 'Mute'}
          </button>
        )}
      </div>
      {expanded && canVolume && controls && (
        <div className="flex items-center gap-2">
          <input
            type="range"
            min={0}
            max={1}
            step={0.01}
            value={draftVolume}
            disabled={busy}
            onChange={(event) => setDraftVolume(Number(event.target.value))}
            className="flex-1 accent-oz-accent disabled:opacity-40"
            aria-label={`${title} volume`}
          />
          <span className="w-10 text-right text-xs tabular-nums text-oz-muted">
            {Math.round(draftVolume * 100)}%
          </span>
          <button
            disabled={busy || Math.abs(draftVolume - controls.volume) < 0.005}
            onClick={() => void write({ volume: draftVolume })}
            className="px-2 py-1 rounded bg-white/10 hover:bg-white/20 disabled:opacity-40 text-xs text-oz-text"
          >
            Apply
          </button>
        </div>
      )}
      {expanded && !controls && !error && <p className="text-xs text-oz-muted">Reading controls…</p>}
      {expanded && error && <p className="text-xs text-red-300">{error}</p>}
      {expanded && busy && <p className="text-xs text-oz-muted">Saving…</p>}
    </div>
  )
}

function WindowsProcessRelayControls({
  processId,
  outputEndpoints,
  relays,
  selectedEndpointId,
  pending,
  onEndpointChange,
  onStart,
  onStop,
}: {
  processId: number
  outputEndpoints: WindowsEndpoint[]
  relays: WindowsProcessRelay[]
  selectedEndpointId: string
  pending: boolean
  onEndpointChange: (endpointId: string) => void
  onStart: (endpointId: string) => void
  onStop: (routeId: string) => void
}) {
  const relay = [...relays].reverse().find((candidate) =>
    candidate.status !== 'stopped' && candidate.status !== 'failed'
  ) ?? [...relays].reverse()[0]
  const active = Boolean(relay && relay.status !== 'stopped' && relay.status !== 'failed')
  const statusLabel = windowsRelayStatusLabel(relay?.status)

  return (
    <div className="mt-3 rounded border border-amber-400/15 bg-amber-400/5 p-3 space-y-2">
      <p className="text-xs font-medium text-amber-100">Experimental relay · PID {processId}</p>
      <div className="flex flex-col gap-2 sm:flex-row sm:items-end">
        <label className="flex flex-1 flex-col gap-1 text-xs text-oz-muted">
          Render output
          <select
            value={selectedEndpointId}
            onChange={(event) => onEndpointChange(event.target.value)}
            disabled={active || pending || outputEndpoints.length === 0}
            className="rounded bg-white/10 px-2 py-2 text-sm text-oz-text disabled:opacity-50"
          >
            {outputEndpoints.length === 0 && <option value="">No output endpoints</option>}
            {outputEndpoints.map((endpoint) => (
              <option key={endpoint.id} value={endpoint.id}>{endpoint.name}</option>
            ))}
          </select>
        </label>
        {active && relay ? (
          <button
            onClick={() => onStop(relay.route_id)}
            disabled={pending}
            className="rounded bg-white/10 px-3 py-2 text-sm text-oz-text hover:bg-white/20 disabled:opacity-40"
          >Stop relay</button>
        ) : (
          <button
            onClick={() => onStart(selectedEndpointId)}
            disabled={pending || !selectedEndpointId}
            className="rounded bg-amber-400/15 px-3 py-2 text-sm text-amber-100 hover:bg-amber-400/25 disabled:opacity-40"
          >Start experimental relay</button>
        )}
      </div>
      {relay && (
        <p className="text-xs text-oz-muted">
          State: {statusLabel} · {relay.origin === 'automatic' ? 'Automatic' : 'Manual'} · Group {relay.capture_group_id} · {relay.verified_application_id ? `verified ${relay.verified_application_id}` : 'raw PID'} · Relay ID {relay.route_id} · Saved route ID {relay.saved_route_id ?? 'none'} · output {(relay.gain_millidb / 1000).toFixed(0)} dB {relay.muted ? 'muted' : 'unmuted'} · source channel map {relay.channel_map ? relay.channel_map.map((channel) => channel + 1).join(', ') : 'endpoint order'} · input {relay.input_packets_received ?? '—'} packets / {relay.input_frames_received ?? '—'} frames · latest capture QPC {relay.latest_capture_qpc_position_100ns ?? '—'} (100 ns units) · capture-to-submit {relay.last_capture_to_submit_us == null ? '—' : `${relay.last_capture_to_submit_us} μs`} (measured through WASAPI submission; excludes playback/driver/device latency) · WASAPI queued output {relay.estimated_output_queue_ms == null ? '—' : `${relay.estimated_output_queue_ms.toFixed(1)} ms`} ({relay.queued_output_frames ?? '—'} frames; estimated) · Core Audio silent-marked {relay.silent_packets_received ?? '—'} packets · mute lease {relay.source_sessions_tracked ?? '—'} tracked / {relay.source_sessions_initial ?? '—'} initial · {relay.rendered_frames} frames submitted / {relay.dropped_frames} renderer-dropped / {relay.fanout_dropped_frames ?? 0} fan-out-dropped
        </p>
      )}
      {relay && <WindowsRelayPcmPeakMeter peakDbfs={relay.relay_pcm_peak_dbfs} />}
      {relay?.error && <p className="text-xs text-red-300">{relay.error}</p>}
      {relay?.detail && <p className="text-xs text-oz-muted">{relay.detail}</p>}
      {relay && <WindowsRelayOperatorHints relay={relay} />}
      <p className="text-xs text-oz-muted">Input counters reflect received packets and Core Audio silent flags. Lease counts describe tracked sessions only, not all source sessions or continuous mute. Frames submitted to WASAPI do not confirm acoustic output. This is transient and not an applied route.</p>
    </div>
  )
}

function WindowsSavedRouteRelay({
  route,
  preflight,
  endpointName,
  preflightLoading,
  preflightError,
  relays,
  activeRelayCount,
  pending,
  onStart,
  onStop,
}: {
  route: AudioIntentRoute
  preflight?: WindowsRoutePreflight
  endpointName?: string
  preflightLoading: boolean
  preflightError: string | null
  relays: WindowsProcessRelay[]
  activeRelayCount: number
  pending: boolean
  onStart: (routeId: string) => void
  onStop: (routeId: string) => void
}) {
  const processId = preflight?.process_id
  const endpointId = preflight?.endpoint_id
  const processRelays = processId == null
    ? []
    : relays.filter((relay) => relay.target_process_id === processId)
  const activeRelay = [...processRelays].reverse().find((relay) =>
    relay.status !== 'stopped' && relay.status !== 'failed'
  )
  const isThisTarget = Boolean(activeRelay && activeRelay.endpoint_id === endpointId)
  const activeElsewhere = Boolean(activeRelay && activeRelay.endpoint_id !== endpointId)
  const atCapacity = !activeRelay && activeRelayCount >= 4
  const latestRelay = activeRelay ?? [...processRelays].reverse()[0]
  const canStartRelay = Boolean(
    route.enabled
      && processId != null
      && endpointId
      && preflight?.experimental_relay_eligibility === 'eligible'
  )
  const preflightStatusLabel = preflight?.status.replaceAll('_', ' ')
  const relayStateLabel = windowsRelayStatusLabel(latestRelay?.status)

  return (
    <div className="mt-3 rounded border border-white/5 bg-black/10 p-3 space-y-2">
      <p className="text-xs font-medium text-oz-text">Saved-route preflight · this status does not apply the route</p>
      {preflight ? (
        <p className="text-xs text-oz-muted">
          {preflightStatusLabel}: {preflight.detail}{endpointName ? ` · output ${endpointName}` : ''}
        </p>
      ) : preflightLoading ? (
        <p className="text-xs text-oz-muted">Refreshing saved-route preflight…</p>
      ) : (
        <p className="text-xs text-red-300">{preflightError ?? 'Preflight result is unavailable.'}</p>
      )}
      {preflight && (
        <p className="text-xs text-oz-muted">
          Experimental relay eligibility: {preflight.experimental_relay_eligibility.replaceAll('_', ' ')} · {preflight.experimental_relay_detail}
        </p>
      )}
      {preflightError && preflight && <p className="text-xs text-red-300">Preflight refresh failed: {preflightError}</p>}
      {canStartRelay && processId != null && endpointId && (
        <>
          <p className="text-xs text-oz-muted">
            Manual start is separate from saved-route auto-reconciliation. Automatic relays may restart after a manual stop until you turn this route's opt-in off. Neither mode applies the saved route or changes Windows defaults.
          </p>
          {latestRelay && (
            <p className="text-xs text-oz-muted">
              {relayStateLabel} · {latestRelay.origin === 'automatic' ? 'Automatic' : 'Manual'} · Group {latestRelay.capture_group_id} · {latestRelay.verified_application_id ? `verified ${latestRelay.verified_application_id}` : 'raw PID'} · Relay ID {latestRelay.route_id} · Saved route ID {latestRelay.saved_route_id ?? 'none'} · output {(latestRelay.gain_millidb / 1000).toFixed(0)} dB {latestRelay.muted ? 'muted' : 'unmuted'} · source channel map {latestRelay.channel_map ? latestRelay.channel_map.map((channel) => channel + 1).join(', ') : 'endpoint order'} · input {latestRelay.input_packets_received ?? '—'} packets / {latestRelay.input_frames_received ?? '—'} frames · latest capture QPC {latestRelay.latest_capture_qpc_position_100ns ?? '—'} (100 ns units) · capture-to-submit {latestRelay.last_capture_to_submit_us == null ? '—' : `${latestRelay.last_capture_to_submit_us} μs`} (measured through WASAPI submission; excludes playback/driver/device latency) · WASAPI queued output {latestRelay.estimated_output_queue_ms == null ? '—' : `${latestRelay.estimated_output_queue_ms.toFixed(1)} ms`} ({latestRelay.queued_output_frames ?? '—'} frames; estimated) · Core Audio silent-marked {latestRelay.silent_packets_received ?? '—'} packets · mute lease {latestRelay.source_sessions_tracked ?? '—'} tracked / {latestRelay.source_sessions_initial ?? '—'} initial · {latestRelay.rendered_frames} frames submitted / {latestRelay.dropped_frames} renderer-dropped / {latestRelay.fanout_dropped_frames ?? 0} fan-out-dropped
              {latestRelay.endpoint_id !== endpointId ? ` · output ${latestRelay.endpoint_id}` : ''}
            </p>
          )}
          {latestRelay && <WindowsRelayPcmPeakMeter peakDbfs={latestRelay.relay_pcm_peak_dbfs} />}
          {latestRelay && <WindowsRelayOperatorHints relay={latestRelay} />}
          {latestRelay?.error && <p className="text-xs text-red-300">{latestRelay.error}</p>}
          {latestRelay?.detail && <p className="text-xs text-oz-muted">{latestRelay.detail}</p>}
          {activeElsewhere && <p className="text-xs text-amber-100">Another relay is active for this PID on a different endpoint; stop it before starting this target.</p>}
          {atCapacity && <p className="text-xs text-amber-100">The four-relay active limit has been reached.</p>}
          {isThisTarget && activeRelay ? (
            <button
              onClick={() => onStop(activeRelay.route_id)}
              disabled={pending}
              className="rounded bg-white/10 px-3 py-2 text-xs text-oz-text hover:bg-white/20 disabled:opacity-40"
            >Stop experimental relay</button>
          ) : (
            <button
              onClick={() => onStart(route.id)}
              disabled={pending || Boolean(activeRelay) || atCapacity}
              className="rounded bg-amber-400/15 px-3 py-2 text-xs text-amber-100 hover:bg-amber-400/25 disabled:opacity-40"
            >Start experimental relay</button>
          )}
        </>
      )}
      {route.enabled && preflight && !canStartRelay && !preflightLoading && !preflightError && (
        <p className="text-xs text-oz-muted">The current preflight did not establish experimental relay eligibility. Refreshing preflight does not start a relay.</p>
      )}
      <p className="text-xs text-oz-muted">
        Input packet/frame and Core Audio silent-flag counts are diagnostic only. Lease counts do not prove all source sessions were found or continuously muted. The relay PCM meter is not acoustic confirmation, and WASAPI frames submitted do not confirm audible output. Experimental and transient only; the 500 ms source-session polling window and unvalidated capture/mute interaction mean duplicate-free playback is not guaranteed.
      </p>
    </div>
  )
}

function WindowsSavedMixBusRelay({
  route, relays, pending, onStart, onStop,
}: {
  route: AudioIntentRoute
  relays: WindowsProcessRelay[]
  pending: boolean
  onStart: (routeId: string) => void
  onStop: (routeId: string) => void
}) {
  const associated = [...relays].reverse().find((relay) => relay.saved_route_id === route.id && relay.status !== 'failed' && relay.status !== 'stopped')
  return <div className="mt-3 rounded border border-amber-400/15 bg-amber-400/5 p-3 space-y-2">
    <p className="text-xs font-medium text-amber-100">Experimental multi-source mix-bus relay</p>
    <p className="text-xs text-oz-muted">Requires eligible stable exe sources and compatible capture, bus, and render formats. The relay uses bounded linear interpolation from a one-second QPC drift estimate for each source; it starts at 0 ppm and returns to 0 ppm after an estimator reset. The estimate is diagnostic and does not establish hardware clock accuracy. This relay does not apply normal saved route policy, guarantee duplicate-free playback, or provide a virtual capture endpoint/driver.</p>
    {associated ? <><p className="text-xs text-oz-muted">{associated.status} · bus {associated.saved_mix_bus_id ?? 'unknown'} · {associated.verified_application_id} · endpoint {associated.endpoint_id}</p>
      {associated.sources?.length ? <div className="space-y-1" aria-label="Per-source drift status">
        {associated.sources.map((source) => (
          <p key={source.source_plumb_id} className="text-xs text-oz-muted">
            {source.source_plumb_id} · {source.estimated_clock_drift_ppm == null ? 'drift estimate pending' : `${source.estimated_clock_drift_ppm > 0 ? '+' : ''}${source.estimated_clock_drift_ppm} ppm`} · {source.capture_packets} packets / {source.capture_frames} frames · {source.capture_dropped_frames} dropped · {source.underrun_frames} underrun / {source.late_frames} late · {source.drift_estimator_resets} estimator resets
            {source.error ? ` · ${source.error}` : ''}
          </p>
        ))}
      </div> : <p className="text-xs text-oz-muted">Per-source drift telemetry is not available.</p>}
      <button type="button" onClick={() => onStop(associated.route_id)} disabled={pending} className="rounded bg-white/10 px-3 py-2 text-sm text-oz-text disabled:opacity-40">Stop bus relay</button></>
      : <button type="button" onClick={() => onStart(route.id)} disabled={pending || !route.enabled} className="rounded bg-amber-400/15 px-3 py-2 text-sm text-amber-100 disabled:opacity-40">Start experimental bus relay</button>}
  </div>
}

function WindowsSavedRouteControls({
  route,
  disabled,
  onSave,
}: {
  route: AudioIntentRoute
  disabled: boolean
  onSave: (routeId: string, gainMillidb: number, muted: boolean, channelMap: number[] | null) => void
}) {
  const [gainMillidb, setGainMillidb] = useState(route.gain_millidb)
  const [muted, setMuted] = useState(route.muted)
  const [channelMapText, setChannelMapText] = useState(route.channel_map?.map((channel) => channel + 1).join(', ') ?? '')
  const parsedChannelMap = (() => {
    const text = channelMapText.trim()
    if (!text) return null
    const channels = text.split(',').map((part) => Number(part.trim()))
    if (channels.length < 1 || channels.length > 8 || channels.some((channel) => !Number.isInteger(channel) || channel < 1 || channel > 8)) {
      return undefined
    }
    return channels.map((channel) => channel - 1)
  })()
  const mapChanged = parsedChannelMap !== undefined
    && JSON.stringify(parsedChannelMap) !== JSON.stringify(route.channel_map)
  useEffect(() => {
    setGainMillidb(route.gain_millidb)
    setMuted(route.muted)
    setChannelMapText(route.channel_map?.map((channel) => channel + 1).join(', ') ?? '')
  }, [route.gain_millidb, route.muted, route.channel_map])
  return (
    <div className="mt-3 rounded border border-white/5 bg-black/10 p-3 space-y-2">
      <p className="text-xs font-medium text-oz-text">Experimental relay output controls · saved route is not applied</p>
      <label className="flex items-center gap-3 text-xs text-oz-muted">
        <span className="w-24 shrink-0">Gain {(gainMillidb / 1000).toFixed(0)} dB</span>
        <input
          type="range"
          min={-60000}
          max={12000}
          step={1000}
          value={gainMillidb}
          onChange={(event) => setGainMillidb(Number(event.target.value))}
          disabled={disabled}
          className="flex-1"
          aria-label="Experimental route gain in decibels"
        />
        <span className="w-14 text-right">-60 to +12</span>
      </label>
      <label className="flex items-center gap-2 text-xs text-oz-muted">
        <input type="checkbox" checked={muted} onChange={(event) => setMuted(event.target.checked)} disabled={disabled} />
        Mute this experimental relay output
      </label>
      <label className="flex flex-col gap-1 text-xs text-oz-muted">
        <span>Source channel for each output channel (1–8 outputs; values 1–8)</span>
        <input
          type="text"
          value={channelMapText}
          onChange={(event) => setChannelMapText(event.target.value)}
          disabled={disabled}
          placeholder="Blank keeps the endpoint channel order"
          className="rounded border border-white/10 bg-black/20 px-2 py-1 text-oz-text"
          aria-label="Experimental route source channel map"
        />
        <span className="text-[11px]">Each number selects one generic source channel for that output; repeated numbers copy a channel and unselected inputs are omitted. Windows speaker layout is unchanged. The number of outputs must match the endpoint mix channel count, and source numbers must exist on the active source.</span>
      </label>
      <button
        type="button"
        onClick={() => parsedChannelMap !== undefined && onSave(route.id, gainMillidb, muted, parsedChannelMap)}
        disabled={disabled || parsedChannelMap === undefined || (gainMillidb === route.gain_millidb && muted === route.muted && !mapChanged)}
        className="rounded bg-white/10 px-3 py-1.5 text-xs text-oz-text hover:bg-white/20 disabled:opacity-40"
      >Save and update relay
      </button>
      <p className="text-[11px] text-amber-100">
        Settings apply only to the experimental relay. A channel-map edit stops associated automatic relays before saving; they may restart on the next reconciliation cycle. Stop a manual relay before changing its map. These controls do not implement or apply the saved Windows route.
      </p>
    </div>
  )
}

function formatMediaTime(milliseconds: number): string {
  const totalSeconds = Math.max(0, Math.floor(milliseconds / 1000))
  const hours = Math.floor(totalSeconds / 3600)
  const minutes = Math.floor((totalSeconds % 3600) / 60)
  const seconds = totalSeconds % 60
  return hours > 0
    ? `${hours}:${String(minutes).padStart(2, '0')}:${String(seconds).padStart(2, '0')}`
    : `${minutes}:${String(seconds).padStart(2, '0')}`
}

function WindowsMediaSeekControl({
  session,
  disabled,
  onSeek,
}: {
  session: WindowsMediaSession
  disabled: boolean
  onSeek: (sessionId: string, positionMs: number, timelineStartMs: number) => void
}) {
  const timeline = session.timeline
  const canSeek = Boolean(
    session.capabilities?.seek
      && timeline
      && Number.isFinite(timeline.min_seek_ms)
      && Number.isFinite(timeline.max_seek_ms)
      && timeline.max_seek_ms > timeline.min_seek_ms
  )
  const initialPosition = timeline
    ? Math.min(timeline.max_seek_ms, Math.max(timeline.min_seek_ms, timeline.position_ms))
    : 0
  const [positionMs, setPositionMs] = useState(initialPosition)

  useEffect(() => {
    if (!disabled) setPositionMs(initialPosition)
  }, [disabled, initialPosition, session.id])

  if (!timeline) return null
  return (
    <div className="mt-2 flex flex-wrap items-center gap-2">
      <span className="text-xs text-oz-muted">
        Position {formatMediaTime(timeline.position_ms - timeline.start_ms)} / {formatMediaTime(timeline.end_ms - timeline.start_ms)}
        {!canSeek ? ' · Seek unsupported' : ''}
      </span>
      {canSeek && (
        <>
          <input
            aria-label={`Seek ${session.title || session.application_id || 'media session'}`}
            type="range"
            min={timeline.min_seek_ms}
            max={timeline.max_seek_ms}
            step={1000}
            value={positionMs}
            onChange={(event) => setPositionMs(Number(event.target.value))}
            disabled={disabled}
            className="min-w-32 flex-1 accent-amber-300 disabled:opacity-40"
          />
          <span className="min-w-12 text-xs text-oz-muted">{formatMediaTime(positionMs - timeline.start_ms)}</span>
          <button
            onClick={() => onSeek(session.id, positionMs, timeline.start_ms)}
            disabled={disabled}
            className="rounded bg-white/10 px-2 py-1 text-xs text-oz-text hover:bg-white/20 disabled:opacity-40"
          >Seek</button>
        </>
      )}
    </div>
  )
}

function WindowsNativeChannelConfigurationControls({
  nodeId,
  endpointId,
  initialConfiguration,
  savedProfileMask,
  onProfileSaved,
}: {
  nodeId: string
  endpointId: string
  initialConfiguration: WindowsNativeChannelConfiguration | null
  savedProfileMask: number | null
  onProfileSaved: () => Promise<void>
}) {
  const [expanded, setExpanded] = useState(false)
  const [configuration, setConfiguration] = useState<WindowsNativeChannelConfiguration | null>(
    initialConfiguration
  )
  const [draftMask, setDraftMask] = useState(
    initialConfiguration ? `0x${initialConfiguration.channel_mask.toString(16)}` : ''
  )
  const [draftPreset, setDraftPreset] = useState(
    initialConfiguration ? speakerPresetForMask(initialConfiguration.channel_mask) : 'custom'
  )
  const [didRead, setDidRead] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [readbackNotice, setReadbackNotice] = useState<string | null>(null)
  const [savedMask, setSavedMask] = useState<number | null>(savedProfileMask)

  useEffect(() => setSavedMask(savedProfileMask), [savedProfileMask])

  const read = useCallback(async () => {
    setDidRead(true)
    setBusy(true)
    try {
      const query = new URLSearchParams({ node_id: nodeId, endpoint_id: endpointId })
      const data = await windowsAudioJson<{
        native_configuration: WindowsNativeChannelConfiguration
      }>(`/audio/endpoints/native-channel-configuration?${query}`)
      setConfiguration(data.native_configuration)
      setDraftMask(`0x${data.native_configuration.channel_mask.toString(16)}`)
      setDraftPreset(speakerPresetForMask(data.native_configuration.channel_mask))
      setReadbackNotice(null)
      setError(null)
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Could not read native speaker layout')
    } finally {
      setBusy(false)
    }
  }, [endpointId, nodeId])

  useEffect(() => {
    if (expanded && !didRead) void read()
  }, [didRead, expanded, read])

  const apply = async () => {
    const normalized = draftMask.trim().replace(/^0x/i, '')
    if (!/^[0-9a-fA-F]{1,8}$/.test(normalized)) {
      setError('Enter a hexadecimal Windows speaker-position mask, such as 0x3f.')
      return
    }
    const channelMask = Number.parseInt(normalized, 16)
    if (!Number.isInteger(channelMask) || channelMask === 0 || channelMask > 0x3ffff) {
      setError('Mask must be non-zero and use only Windows speaker-position bits 0 through 17.')
      return
    }
    setBusy(true)
    try {
      const data = await windowsAudioJson<{
        native_configuration: WindowsNativeChannelConfiguration
      }>('/audio/endpoints/native-channel-configuration', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ node_id: nodeId, endpoint_id: endpointId, channel_mask: channelMask }),
      })
      setConfiguration(data.native_configuration)
      setDraftMask(`0x${data.native_configuration.channel_mask.toString(16)}`)
      setDraftPreset(speakerPresetForMask(data.native_configuration.channel_mask))
      setReadbackNotice(data.native_configuration.channel_mask === channelMask
        ? `Windows read back the requested mask 0x${channelMask.toString(16)}.`
        : `Windows read back 0x${data.native_configuration.channel_mask.toString(16)} instead of 0x${channelMask.toString(16)}; the displayed layout reflects the driver readback.`)
      setError(null)
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Could not set native speaker layout')
    } finally {
      setBusy(false)
    }
  }

  const saveCurrentProfile = async () => {
    if (!configuration) return
    setBusy(true)
    setError(null)
    try {
      const response = await windowsAudioJson<{
        profile: AudioIntentEndpointLayout
      }>('/audio/endpoints/layout-profiles', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ node_id: nodeId, endpoint_id: endpointId }),
      })
      setSavedMask(response.profile.channel_mask)
      setReadbackNotice(`Saved native Windows layout 0x${response.profile.channel_mask.toString(16)} in Ozma for this endpoint.`)
      await onProfileSaved()
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Could not save endpoint layout profile')
    } finally {
      setBusy(false)
    }
  }

  const applySavedProfile = async () => {
    setBusy(true)
    setError(null)
    try {
      const response = await windowsAudioJson<{
        native_configuration: WindowsNativeChannelConfiguration
      }>('/audio/endpoints/layout-profiles/apply', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ node_id: nodeId, endpoint_id: endpointId }),
      })
      setConfiguration(response.native_configuration)
      setDraftMask(`0x${response.native_configuration.channel_mask.toString(16)}`)
      setDraftPreset(speakerPresetForMask(response.native_configuration.channel_mask))
      setReadbackNotice(`Applied saved Ozma profile; Windows read back 0x${response.native_configuration.channel_mask.toString(16)}.`)
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Could not apply saved endpoint layout')
    } finally {
      setBusy(false)
    }
  }

  const deleteSavedProfile = async () => {
    setBusy(true)
    setError(null)
    try {
      const query = new URLSearchParams({ node_id: nodeId, endpoint_id: endpointId })
      await windowsAudioJson(`/audio/endpoints/layout-profiles?${query}`, { method: 'DELETE' })
      setSavedMask(null)
      setReadbackNotice('Removed the saved Ozma profile. Windows speaker configuration was not changed.')
      await onProfileSaved()
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Could not remove saved endpoint layout')
    } finally {
      setBusy(false)
    }
  }

  const previewMask = draftMask.trim().replace(/^0x/i, '')
  const previewMaskValue = /^[0-9a-fA-F]{1,8}$/.test(previewMask)
    ? Number.parseInt(previewMask, 16)
    : 0
  const previewMaskValid = previewMaskValue > 0 && previewMaskValue <= 0x3ffff
  const previewSpeakers = previewMaskValid ? speakerNamesForMask(previewMaskValue) : []

  return (
    <div className="mt-3 border-t border-white/5 pt-3 space-y-2">
      <button
        onClick={() => setExpanded((value) => !value)}
        className="px-2 py-1 rounded bg-white/10 hover:bg-white/20 text-xs text-oz-text"
      >
        {expanded ? 'Hide native layout controls' : 'Change native Windows speaker layout'}
      </button>
      {expanded && (
        <>
          <button
            onClick={() => void read()}
            disabled={busy}
            className="ml-2 px-2 py-1 rounded bg-white/10 hover:bg-white/20 disabled:opacity-40 text-xs text-oz-text"
          >
            Read from Windows
          </button>
          <p className="text-xs text-oz-muted">
            Writes the speaker mask through this endpoint driver’s IAudioChannelConfig interface and reads back the result. This changes the native Windows endpoint setting; Windows or the driver may reject unsupported layouts.
          </p>
          <p className="text-xs text-oz-muted">
            Saved Ozma endpoint profile: {savedMask == null ? 'none' : `0x${savedMask.toString(16)}`}. This is a persisted native device mask, separate from per-route software channel mapping. Reapply it explicitly after reconnect or if Windows/driver state differs.
          </p>
          {configuration && (
            <p className="text-xs text-oz-muted">
              Current Windows layout: 0x{configuration.channel_mask.toString(16)}
              {configuration.speakers.length ? ` · ${configuration.speakers.map((name) => name.replaceAll('_', ' ')).join(', ')}` : ''}
            </p>
          )}
          <div className="flex items-center gap-2">
            <label htmlFor={`native-layout-preset-${endpointId}`} className="text-xs text-oz-muted">Windows speaker layout</label>
            <select
              id={`native-layout-preset-${endpointId}`}
              value={draftPreset}
              disabled={busy}
              onChange={(event) => {
                const presetId = event.target.value
                setDraftPreset(presetId)
                const preset = WINDOWS_SPEAKER_PRESETS.find((item) => item.id === presetId)
                if (preset) setDraftMask(`0x${preset.mask.toString(16)}`)
                setReadbackNotice(null)
              }}
              className="max-w-xs rounded bg-white/10 px-2 py-1 text-xs text-oz-text"
            >
              {WINDOWS_SPEAKER_PRESETS.map((preset) => (
                <option key={preset.id} value={preset.id}>{preset.label}</option>
              ))}
              <option value="custom">Custom mask</option>
            </select>
          </div>
          <div className="flex items-center gap-2">
            <label htmlFor={`native-layout-${endpointId}`} className="text-xs text-oz-muted">Custom mask</label>
            <input
              id={`native-layout-${endpointId}`}
              value={draftMask}
              disabled={busy || draftPreset !== 'custom'}
              onChange={(event) => {
                setDraftMask(event.target.value)
                setDraftPreset('custom')
                setReadbackNotice(null)
              }}
              placeholder="0x3f"
              className="w-28 rounded bg-white/10 px-2 py-1 text-xs text-oz-text disabled:opacity-50"
              spellCheck={false}
            />
            <span className="text-xs text-oz-muted">{previewSpeakers.length ? previewSpeakers.join(', ') : 'No recognized positions'}</span>
            <button
              onClick={() => void apply()}
              disabled={busy || !draftMask.trim() || (draftPreset === 'custom' && !previewMaskValid)}
              className="px-2 py-1 rounded bg-white/10 hover:bg-white/20 disabled:opacity-40 text-xs text-oz-text"
            >
              Apply native layout
            </button>
          </div>
          <div className="flex flex-wrap gap-2">
            <button
              type="button"
              onClick={() => void saveCurrentProfile()}
              disabled={busy || !configuration}
              className="px-2 py-1 rounded bg-white/10 hover:bg-white/20 disabled:opacity-40 text-xs text-oz-text"
            >Save current Windows layout to Ozma</button>
            {savedMask != null && (
              <>
                <button
                  type="button"
                  onClick={() => void applySavedProfile()}
                  disabled={busy}
                  className="px-2 py-1 rounded bg-white/10 hover:bg-white/20 disabled:opacity-40 text-xs text-oz-text"
                >Apply saved Ozma layout</button>
                <button
                  type="button"
                  onClick={() => void deleteSavedProfile()}
                  disabled={busy}
                  className="px-2 py-1 rounded bg-white/10 hover:bg-white/20 disabled:opacity-40 text-xs text-oz-text"
                >Remove saved profile</button>
              </>
            )}
          </div>
          {busy && <p className="text-xs text-oz-muted">Reading or applying…</p>}
          {readbackNotice && <p className="text-xs text-oz-muted">{readbackNotice}</p>}
          {error && <p className="text-xs text-red-300">{error}</p>}
        </>
      )}
    </div>
  )
}

function WindowsCoreAudioPanel({
  nodes,
  activeNodeId,
  onSupportedChange,
}: {
  nodes: NodeInfo[]
  activeNodeId: string | null
  onSupportedChange: (supported: boolean) => void
}) {
  const [checked, setChecked] = useState(false)
  const [selectedNodeId, setSelectedNodeId] = useState('')
  const [unsupportedNode, setUnsupportedNode] = useState(false)
  const [nonWindowsNode, setNonWindowsNode] = useState(false)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [mediaError, setMediaError] = useState<string | null>(null)
  const [mediaNotice, setMediaNotice] = useState<string | null>(null)
  const [mediaSeekPending, setMediaSeekPending] = useState(false)
  const [channelTestEndpointId, setChannelTestEndpointId] = useState('')
  const [channelTest, setChannelTest] = useState<WindowsChannelTestStatus | null>(null)
  const [channelTestError, setChannelTestError] = useState<string | null>(null)
  const [channelTestPending, setChannelTestPending] = useState(false)
  const [graph, setGraph] = useState<WindowsAudioGraph | null>(null)
  const [graphNodeId, setGraphNodeId] = useState('')
  const [appliesRoutes, setAppliesRoutes] = useState(false)
  const [truncated, setTruncated] = useState(false)
  const [intentDocument, setIntentDocument] = useState<AudioIntentDocument | null>(null)
  const [intentLoading, setIntentLoading] = useState(false)
  const [intentSaving, setIntentSaving] = useState(false)
  const [intentError, setIntentError] = useState<string | null>(null)
  const [routeControlsNotice, setRouteControlsNotice] = useState<string | null>(null)
  const [routePreflight, setRoutePreflight] = useState<WindowsRoutePreflight[]>([])
  const [routePreflightLoading, setRoutePreflightLoading] = useState(false)
  const [routePreflightError, setRoutePreflightError] = useState<string | null>(null)
  const [selectedIntentStreamId, setSelectedIntentStreamId] = useState('')
  const [selectedIntentEndpointId, setSelectedIntentEndpointId] = useState('')
  const [dormantExecutablePath, setDormantExecutablePath] = useState('')
  const [processRelays, setProcessRelays] = useState<WindowsProcessRelay[]>([])
  const [relayError, setRelayError] = useState<string | null>(null)
  const [routeReconciliationPreview, setRouteReconciliationPreview] = useState<WindowsRouteReconciliationPreview | null>(null)
  const [routeReconciliationPreviewError, setRouteReconciliationPreviewError] = useState<string | null>(null)
  const [relayActionPending, setRelayActionPending] = useState(false)
  const [relayEndpointByPid, setRelayEndpointByPid] = useState<Record<string, string>>({})
  const audioNodes = useMemo(() => nodes.filter((node) => Boolean(node.api_port)), [nodes])
  const selectedGraphIsWindows = graphNodeId === selectedNodeId && Boolean(
    graph?.backends.some((backend) => backend.id === 'windows.wasapi' || backend.id === 'windows.gstmtc')
  )

  useEffect(() => {
    if (audioNodes.some((node) => node.id === selectedNodeId)) return
    const preferred = audioNodes.find((node) => node.id === activeNodeId) ?? audioNodes[0]
    setSelectedNodeId(preferred?.id ?? '')
    if (preferred) {
      setChecked(false)
      setLoading(true)
    }
  }, [activeNodeId, audioNodes, selectedNodeId])

  useEffect(() => {
    setChannelTest(null)
    setChannelTestError(null)
  }, [selectedNodeId])

  const refresh = useCallback(async () => {
    setRoutePreflight([])
    setRoutePreflightLoading(Boolean(selectedNodeId))
    setRoutePreflightError(null)
    if (!selectedNodeId) {
      setGraph(null)
      setGraphNodeId('')
      setUnsupportedNode(false)
      setNonWindowsNode(false)
      setChecked(true)
      setLoading(false)
      onSupportedChange(false)
      return
    }
    try {
      const query = new URLSearchParams({ node_id: selectedNodeId })
      const response = await apiFetch(`${API}/audio/graph?${query}`)
      if (response.status === 501) {
        setGraph(null)
        setGraphNodeId('')
        setUnsupportedNode(true)
        setChecked(true)
        onSupportedChange(false)
        return
      }
      if (!response.ok) {
        throw new Error(`Windows audio graph unavailable (${response.status})`)
      }
      const data = (await response.json()) as WindowsAudioGraphResponse
      const hasWindowsAudio = data.graph.backends.some(
        (backend) => backend.id === 'windows.wasapi' || backend.id === 'windows.gstmtc'
      )
      if (!hasWindowsAudio) {
        setGraph(null)
        setGraphNodeId('')
        setUnsupportedNode(false)
        setNonWindowsNode(true)
        setChecked(true)
        onSupportedChange(false)
        return
      }
      setGraph(data.graph)
      setGraphNodeId(selectedNodeId)
      setAppliesRoutes(data.applies_routes)
      setTruncated(Boolean(data.graph.truncated))
      setUnsupportedNode(false)
      setNonWindowsNode(false)
      setChecked(true)
      onSupportedChange(true)
      setError(null)
      setMediaError(null)
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Windows audio inventory unavailable')
      setRoutePreflight([])
      setRoutePreflightLoading(false)
      setRoutePreflightError('Fresh graph inventory is unavailable')
      setChecked(true)
      onSupportedChange(false)
    } finally {
      setLoading(false)
    }
  }, [onSupportedChange, selectedNodeId])

  useEffect(() => {
    if (!selectedGraphIsWindows || !selectedNodeId) {
      setIntentDocument(null)
      setIntentError(null)
      setIntentLoading(false)
      return
    }
    let cancelled = false
    setIntentLoading(true)
    setIntentError(null)
    const query = new URLSearchParams({ node_id: selectedNodeId })
    windowsAudioJson<{ document: AudioIntentDocument; applies_routes: boolean }>(
      `/audio/routing-intent?${query}`
    )
      .then((response) => {
        if (!cancelled) setIntentDocument(response.document)
      })
      .catch((error) => {
        if (!cancelled) {
          setIntentDocument(null)
          setIntentError(error instanceof Error ? error.message : 'Could not load saved route intent')
        }
      })
      .finally(() => {
        if (!cancelled) setIntentLoading(false)
      })
    return () => { cancelled = true }
  }, [selectedGraphIsWindows, selectedNodeId])

  useEffect(() => {
    if (!selectedGraphIsWindows || !selectedNodeId || !graph || !intentDocument) {
      setRoutePreflight([])
      setRoutePreflightLoading(false)
      setRoutePreflightError(null)
      return
    }
    let cancelled = false
    setRoutePreflight([])
    setRoutePreflightLoading(true)
    setRoutePreflightError(null)
    const query = new URLSearchParams({ node_id: selectedNodeId })
    windowsAudioJson<WindowsRoutePreflightResponse>(`/audio/routing-preflight?${query}`)
      .then((response) => {
        if (!cancelled) setRoutePreflight(response.preflight.routes ?? [])
      })
      .catch((error) => {
        if (!cancelled) {
          setRoutePreflight([])
          setRoutePreflightError(error instanceof Error ? error.message : 'Could not preflight saved routes')
        }
      })
      .finally(() => {
        if (!cancelled) setRoutePreflightLoading(false)
      })
    return () => { cancelled = true }
  }, [graph, intentDocument, selectedGraphIsWindows, selectedNodeId])

  const refreshProcessRelays = useCallback(async () => {
    if (!selectedGraphIsWindows || !selectedNodeId) {
      setProcessRelays([])
      setRelayError(null)
      setRouteReconciliationPreview(null)
      setRouteReconciliationPreviewError(null)
      return
    }
    const query = new URLSearchParams({ node_id: selectedNodeId })
    try {
      const response = await windowsAudioJson<{ relays: WindowsProcessRelay[] }>(
        `/audio/process-relays?${query}`
      )
      setProcessRelays(response.relays ?? [])
      setRelayError(null)
    } catch (error) {
      setRelayError(error instanceof Error ? error.message : 'Could not read experimental relay status')
    }
    try {
      const response = await windowsAudioJson<{ preview: WindowsRouteReconciliationPreview }>(
        `/audio/routing-reconciliation-preview?${query}`
      )
      setRouteReconciliationPreview(response.preview)
      setRouteReconciliationPreviewError(null)
    } catch (error) {
      setRouteReconciliationPreview(null)
      setRouteReconciliationPreviewError(
        error instanceof Error ? error.message : 'Could not read reconciliation preview'
      )
    }
  }, [selectedGraphIsWindows, selectedNodeId])

  useEffect(() => {
    void refreshProcessRelays()
    const id = setInterval(refreshProcessRelays, 1000)
    return () => clearInterval(id)
  }, [refreshProcessRelays])

  const refreshChannelTest = useCallback(async () => {
    if (!selectedGraphIsWindows || !selectedNodeId) {
      setChannelTest(null)
      setChannelTestError(null)
      return
    }
    const query = new URLSearchParams({ node_id: selectedNodeId })
    try {
      const response = await windowsAudioJson<{ test: WindowsChannelTestStatus | null }>(
        `/audio/endpoints/channel-test?${query}`
      )
      setChannelTest(response.test)
      setChannelTestError(null)
    } catch (error) {
      setChannelTestError(error instanceof Error ? error.message : 'Could not read channel-test status')
    }
  }, [selectedGraphIsWindows, selectedNodeId])

  useEffect(() => {
    void refreshChannelTest()
    if (!selectedGraphIsWindows || !selectedNodeId || channelTest?.state !== 'running') return
    const id = setInterval(refreshChannelTest, 300)
    return () => clearInterval(id)
  }, [channelTest?.state, refreshChannelTest, selectedGraphIsWindows, selectedNodeId])

  useEffect(() => {
    if (!selectedGraphIsWindows || !graph || !selectedNodeId) {
      setChannelTestEndpointId('')
      return
    }
    const activeOutputs = graph.endpoints.filter((endpoint) =>
      endpoint.direction === 'sink' && endpoint.active
    )
    if (channelTest?.state === 'running' || channelTest?.state === 'starting') return
    if (activeOutputs.some((endpoint) => endpoint.id === channelTestEndpointId)) return
    setChannelTestEndpointId(activeOutputs[0]?.id ?? '')
  }, [channelTest?.state, channelTestEndpointId, graph, selectedGraphIsWindows, selectedNodeId])

  const startChannelTest = async () => {
    if (!channelTestEndpointId) return
    setChannelTestPending(true)
    setChannelTestError(null)
    try {
      const response = await windowsAudioJson<{ test: WindowsChannelTestStatus }>(
        '/audio/endpoints/channel-test',
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ node_id: selectedNodeId, endpoint_id: channelTestEndpointId }),
        }
      )
      setChannelTest(response.test)
    } catch (error) {
      setChannelTestError(error instanceof Error ? error.message : 'Could not start speaker channel test')
      void refreshChannelTest()
    } finally {
      setChannelTestPending(false)
    }
  }

  const stopChannelTest = async () => {
    if (!channelTest?.test_id) return
    setChannelTestPending(true)
    setChannelTestError(null)
    try {
      const query = new URLSearchParams({ node_id: selectedNodeId, test_id: channelTest.test_id })
      const response = await windowsAudioJson<{ test: WindowsChannelTestStatus }>(
        `/audio/endpoints/channel-test?${query}`,
        { method: 'DELETE' }
      )
      setChannelTest(response.test)
    } catch (error) {
      setChannelTestError(error instanceof Error ? error.message : 'Could not stop speaker channel test')
    } finally {
      setChannelTestPending(false)
    }
  }

  const startProcessRelay = async (targetProcessId: number, endpointId: string) => {
    setRelayActionPending(true)
    setRelayError(null)
    try {
      await windowsAudioJson('/audio/process-relays', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          node_id: selectedNodeId,
          target_process_id: targetProcessId,
          endpoint_id: endpointId,
        }),
      })
      await refreshProcessRelays()
    } catch (error) {
      setRelayError(error instanceof Error ? error.message : 'Could not start experimental process relay')
    } finally {
      setRelayActionPending(false)
    }
  }

  const startSavedRouteRelay = async (routeId: string) => {
    setRelayActionPending(true)
    setRelayError(null)
    try {
      const query = new URLSearchParams({ node_id: selectedNodeId })
      await windowsAudioJson(
        `/audio/routing-intent/${encodeURIComponent(routeId)}/experimental-relay?${query}`,
        { method: 'POST' }
      )
      await Promise.all([refreshProcessRelays(), refresh()])
    } catch (error) {
      setRelayError(error instanceof Error ? error.message : 'Could not start experimental relay for saved route')
    } finally {
      setRelayActionPending(false)
    }
  }

  const stopProcessRelay = async (routeId: string) => {
    setRelayActionPending(true)
    setRelayError(null)
    try {
      const query = new URLSearchParams({ node_id: selectedNodeId })
      await windowsAudioJson(`/audio/process-relays/${encodeURIComponent(routeId)}?${query}`, {
        method: 'DELETE',
      })
      await refreshProcessRelays()
    } catch (error) {
      setRelayError(error instanceof Error ? error.message : 'Could not stop experimental process relay')
    } finally {
      setRelayActionPending(false)
    }
  }

  const saveIntentDocument = async (document: AudioIntentDocument) => {
    setIntentSaving(true)
    setIntentError(null)
    try {
      const response = await windowsAudioJson<{ document: AudioIntentDocument; applies_routes: boolean }>(
        '/audio/routing-intent',
        {
          method: 'PUT',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ node_id: selectedNodeId, ...document }),
        }
      )
      setIntentDocument(response.document)
    } catch (error) {
      setIntentError(error instanceof Error ? error.message : 'Could not save route intent')
    } finally {
      setIntentSaving(false)
    }
  }

  const saveSavedRouteControls = async (routeId: string, gainMillidb: number, muted: boolean, channelMap: number[] | null) => {
    setIntentSaving(true)
    setIntentError(null)
    setRouteControlsNotice(null)
    try {
      const response = await windowsAudioJson<{
        gain_millidb: number
        muted: boolean
        channel_map: number[] | null
        live_outputs_updated: number
        live_update_status: string
        automatic_relays_stopped?: number
        channel_map_status?: string
      }>(`/audio/routing-intent/${encodeURIComponent(routeId)}/controls`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          node_id: selectedNodeId,
          gain_millidb: gainMillidb,
          muted,
          ...(JSON.stringify(channelMap) !== JSON.stringify(intentDocument?.routes.find((route) => route.id === routeId)?.channel_map)
            ? channelMap == null ? { clear_channel_map: true } : { channel_map: channelMap }
            : {}),
        }),
      })
      setIntentDocument((current) => current ? {
        ...current,
        routes: current.routes.map((route) => route.id === routeId
          ? { ...route, gain_millidb: gainMillidb, muted, channel_map: response.channel_map }
          : route),
      } : current)
      setRouteControlsNotice(response.automatic_relays_stopped
        ? `Saved channel map and stopped ${response.automatic_relays_stopped} automatic relay(s); opted-in routes can restart with the new map.`
        : response.live_outputs_updated > 0
        ? `Saved and updated ${response.live_outputs_updated} experimental output owner(s).`
        : 'Saved; these settings will be used when an experimental relay starts.')
      await refreshProcessRelays()
    } catch (error) {
      setIntentError(error instanceof Error ? error.message : 'Could not update experimental route controls')
    } finally {
      setIntentSaving(false)
    }
  }

  const setIntentRoute = async (
    applicationId: string,
    applicationName: string,
    endpointId: string,
    endpointName: string,
    endpointKind: WindowsEndpoint['kind'],
    enabled: boolean,
  ) => {
    if (!intentDocument || applicationId.startsWith('windows.session.unknown:')) return
    const matchingAppPlumbs = intentDocument.plumbs.filter(
      (plumb) => plumb.kind === 'application' && plumb.matching.application_id === applicationId
    )
    const appPlumb = matchingAppPlumbs[0] ?? {
      id: newAudioIntentId('app'),
      name: applicationName,
      kind: 'application' as const,
      direction: 'source' as const,
      matching: { application_id: applicationId },
    }
    const endpointPlumbKind: AudioIntentPlumb['kind'] = endpointKind === 'virtual'
      ? 'virtual_device'
      : endpointKind === 'network' ? 'network' : 'physical_device'
    const matchingEndpointPlumbs = intentDocument.plumbs.filter(
      (plumb) => plumb.kind === endpointPlumbKind && plumb.matching.device?.stable_id === endpointId
    )
    const endpointPlumb = matchingEndpointPlumbs[0] ?? {
      id: newAudioIntentId('device'),
      name: endpointName,
      kind: endpointPlumbKind,
      direction: 'sink' as const,
      matching: { device: { stable_id: endpointId } },
    }
    const appPlumbIds = new Set(matchingAppPlumbs.map((plumb) => plumb.id))
    appPlumbIds.add(appPlumb.id)
    const endpointPlumbIds = new Set(matchingEndpointPlumbs.map((plumb) => plumb.id))
    endpointPlumbIds.add(endpointPlumb.id)
    const matchingRoutes = intentDocument.routes.filter((route) =>
      appPlumbIds.has(route.source_id) && endpointPlumbIds.has(route.destination_id)
    )
    const existingRoute = matchingRoutes[0]
    const nextRoutes = existingRoute
      ? intentDocument.routes.map((route) => appPlumbIds.has(route.source_id) && endpointPlumbIds.has(route.destination_id)
        ? { ...route, enabled }
        : route)
      : enabled
        ? [...intentDocument.routes, {
            id: newAudioIntentId('route'),
            source_id: appPlumb.id,
            destination_id: endpointPlumb.id,
            enabled: true,
            experimental_auto_reconcile: false,
            gain_millidb: 0,
            muted: false,
            channel_map: null,
          }]
        : intentDocument.routes
    const nextDocument: AudioIntentDocument = {
      ...intentDocument,
      plumbs: [
        ...intentDocument.plumbs,
        ...(intentDocument.plumbs.some((plumb) => plumb.id === appPlumb.id) ? [] : [appPlumb]),
        ...(intentDocument.plumbs.some((plumb) => plumb.id === endpointPlumb.id) ? [] : [endpointPlumb]),
      ],
      routes: nextRoutes,
    }
    await saveIntentDocument(nextDocument)
  }

  const addIntentRoute = async () => {
    const stream = graph?.streams.find((item) => item.id === selectedIntentStreamId)
    const endpoint = graph?.endpoints.find((item) => item.id === selectedIntentEndpointId)
    if (!stream || !endpoint) return
    await setIntentRoute(
      stream.application_user_model_id || stream.application_id,
      stream.name,
      endpoint.id,
      endpoint.name,
      endpoint.kind,
      true,
    )
  }

  const addDormantIntentRoute = async () => {
    const matcher = windowsExecutableApplicationId(dormantExecutablePath)
    if (!matcher.applicationId) return
    const endpoint = graph?.endpoints.find((item) => item.id === selectedIntentEndpointId)
    if (!endpoint) return
    await setIntentRoute(
      matcher.applicationId,
      'Executable path application',
      endpoint.id,
      endpoint.name,
      endpoint.kind,
      true,
    )
  }

  const removeIntentRoute = async (routeId: string) => {
    if (!intentDocument) return
    await saveIntentDocument({
      ...intentDocument,
      routes: intentDocument.routes.filter((route) => route.id !== routeId),
    })
  }

  useEffect(() => {
    void refresh()
    const id = setInterval(refresh, 10000)
    return () => clearInterval(id)
  }, [refresh])

  const sendMediaAction = async (
    sessionId: string,
    action: 'play' | 'pause' | 'toggle_play_pause' | 'next' | 'previous'
  ) => {
    try {
      setMediaError(null)
      setMediaNotice(null)
      await windowsAudioJson('/audio/media/command', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ node_id: selectedNodeId, session_id: sessionId, action }),
      })
      await refresh()
    } catch (e) {
      setMediaError(e instanceof Error ? e.message : 'Media command failed')
    }
  }

  const sendMediaSeek = async (
    sessionId: string,
    requestedPositionMs: number,
    timelineStartMs: number
  ) => {
    setMediaSeekPending(true)
    setMediaError(null)
    setMediaNotice(null)
    try {
      const response = await apiFetch(`${API}/audio/media/seek`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          node_id: selectedNodeId,
          session_id: sessionId,
          requested_position_ms: requestedPositionMs,
        }),
      })
      const body = await response.json() as { error?: string; result?: WindowsMediaSeekResult }
      if (body.result) {
        const target = body.result.target_position_ms
        const outcome = !body.result.supported
          ? 'Seeking is unsupported for this session'
          : body.result.accepted
            ? 'Windows accepted'
            : 'Windows did not accept'
        setMediaNotice(
          `${outcome} the seek request${target == null ? '' : `; requested ${formatMediaTime(body.result.requested_position_ms - timelineStartMs)}, target ${formatMediaTime(target - timelineStartMs)}`}. Playback position was not read back.`
        )
      }
      if (!response.ok) {
        if (body.result) await refresh()
        throw new Error(body.error ?? `Seek failed (${response.status})`)
      }
      await refresh()
    } catch (e) {
      setMediaError(e instanceof Error ? e.message : 'Media seek failed')
    } finally {
      setMediaSeekPending(false)
    }
  }

  if (!checked && loading) {
    return <p className="text-xs text-oz-muted">Checking for native Windows audio…</p>
  }

  const endpoints = graph?.endpoints ?? []
  const streams = graph?.streams ?? []
  const intentStreams = streams.filter(
    (stream) => stream.direction === 'source' && !stream.application_id.startsWith('windows.session.unknown:')
  )
  const outputEndpoints = endpoints.filter((endpoint) => endpoint.direction === 'sink')
  const matrixOutputEndpoints = outputEndpoints.filter(
    (endpoint) => endpoint.kind === 'physical' || endpoint.kind === 'virtual'
  )
  const applicationsById = new Map<string, { applicationId: string; name: string; streams: WindowsStream[] }>()
  for (const stream of intentStreams) {
    const app = applicationsById.get(stream.application_id)
    if (app) app.streams.push(stream)
    else applicationsById.set(stream.application_id, {
      applicationId: stream.application_id,
      name: stream.name,
      streams: [stream],
    })
  }
  for (const plumb of intentDocument?.plumbs ?? []) {
    const applicationId = plumb.kind === 'application' ? plumb.matching.application_id : null
    if (!applicationId || applicationId.startsWith('windows.session.unknown:')) continue
    if (!applicationsById.has(applicationId)) {
      applicationsById.set(applicationId, {
        applicationId,
        name: plumb.name || 'Saved application',
        streams: [],
      })
    }
  }
  const savedApplicationIds = new Set(
    (intentDocument?.plumbs ?? [])
      .filter((plumb) => plumb.kind === 'application')
      .map((plumb) => plumb.matching.application_id)
      .filter((applicationId): applicationId is string => Boolean(applicationId)),
  )
  const matrixApplications = [...applicationsById.values()]
    .sort((a, b) => Number(savedApplicationIds.has(b.applicationId)) - Number(savedApplicationIds.has(a.applicationId))
      || a.name.localeCompare(b.name)
      || a.applicationId.localeCompare(b.applicationId))
  const visibleMatrixApplications = matrixApplications.slice(0, 20)
  const visibleMatrixEndpoints = matrixOutputEndpoints.slice(0, 8)
  const dormantPathValidation = windowsExecutableApplicationId(dormantExecutablePath)
  const mediaSessions = graph?.media_sessions ?? []
  const routes = graph?.routes ?? []
  const activeRelayCount = processRelays.filter((relay) =>
    relay.status !== 'stopped' && relay.status !== 'failed'
  ).length
  const preflightByRouteId = new Map(routePreflight.map((item) => [item.route_id, item]))
  const changes = graph?.changes
  const defaultChangeObserved = Boolean(
    changes?.system_defaults_changed
    || changes?.notifications?.events.some((event) => event.kind === 'default_changed'),
  )
  const visibleStreams = streams.slice(0, 40)
  const artworkSessionIds = new Set(
    mediaSessions.filter((session) => session.artwork_available).slice(0, 8).map((session) => session.id),
  )
  const observedOutputId = graph?.defaults.system_output_id
  const observedOutputName = endpoints.find((endpoint) => endpoint.id === observedOutputId)?.name
  return (
    <section className="space-y-4">
      {!nonWindowsNode && <div>
        <h2 className="text-lg font-medium text-oz-text">Windows Core Audio</h2>
        <p className="text-sm text-oz-muted mt-1">
          Endpoint and session volume/mute plus advertised media controls. Normal saved route policy is not applied (applies_routes: false); supported experimental relays may run separately and do not guarantee duplicate-free playback. Windows Sound Settings and Volume Mixer links provide user-driven recovery and per-app device selection where Windows exposes them.
        </p>
        <p className="text-xs text-amber-200 mt-2">
          Ozma virtual audio endpoints: unavailable. The Ozma-managed virtual driver is not integrated, so app-to-app routing through a virtual endpoint is unavailable. This status does not inspect third-party driver installation or Windows Code Integrity state.
        </p>
      </div>}
      <div className="flex items-center gap-3">
        <label htmlFor="windows-audio-node" className="text-xs text-oz-muted">Audio node</label>
        <select
          id="windows-audio-node"
          value={selectedNodeId}
          disabled={channelTest?.state === 'running' || channelTest?.state === 'starting'}
          onChange={(event) => {
            setSelectedNodeId(event.target.value)
            setChecked(false)
            setLoading(true)
          }}
          className="max-w-sm rounded bg-white/10 px-3 py-2 text-sm text-oz-text"
        >
          {audioNodes.length === 0 && <option value="">No nodes with an API port</option>}
          {audioNodes.map((node) => (
            <option key={node.id} value={node.id}>{node.id}{node.id === activeNodeId ? ' (active)' : ''}</option>
          ))}
        </select>
      </div>
      {unsupportedNode && (
        <p className="text-sm text-oz-muted">
          This node does not provide the Windows audio graph API (501). Select another node to check its audio capabilities.
        </p>
      )}
      {nonWindowsNode && (
        <p className="text-sm text-oz-muted">
          This node reports a non-Windows audio graph. Windows Core Audio controls are hidden; the existing PipeWire controls remain available below.
        </p>
      )}
      {!selectedNodeId && (
        <p className="text-sm text-oz-muted">
          Register a node with an API port, then select it to inspect its audio capabilities.
        </p>
      )}
      {!unsupportedNode && !nonWindowsNode && selectedNodeId && (
      <>
      {error && <p className="text-sm text-red-300">{error}</p>}

      {graph && (
        <div className="rounded-lg border border-white/5 bg-oz-surface px-4 py-3 space-y-1">
          <p className="text-sm text-oz-text">
            Default device policy: <span className="font-medium">{graph.defaults.policy.replaceAll('_', ' ')}</span>
            {' · '}{graph.defaults.status.replaceAll('_', ' ')}
          </p>
          <p className="text-xs text-oz-muted">
            System output: {graph.defaults.system_output_id ?? 'Unavailable'} · System input: {graph.defaults.system_input_id ?? 'Unavailable'}
          </p>
          <p className="text-xs text-oz-muted">
            {routes.length} persisted route {routes.length === 1 ? 'intent' : 'intents'} · {routes.length ? [...new Set(routes.map((route) => route.status))].join(', ') : 'none'} · applies_routes: {String(appliesRoutes)}
          </p>
          <p className="text-xs text-oz-muted">Stored route intent is visible here; Windows routing is not currently applied.</p>
          <p className="text-xs text-oz-muted">
            Windows Volume Mixer can assign an output device to each app. This is a Windows-managed preference; Ozma cannot read or write it through the supported audio APIs.{' '}
            <a
              href="ms-settings:apps-volume"
              target="_blank"
              rel="noopener noreferrer"
              className="text-oz-accent underline underline-offset-2"
            >
              Open Windows Volume Mixer
            </a>
            .
          </p>
          {changes?.observed && (
            <p className="text-xs text-oz-muted">
              Since the prior snapshot: {changes.endpoints_added.length ? `connected ${changes.endpoints_added.length} endpoint(s)` : ''}
              {changes.endpoints_added.length && changes.endpoints_removed.length ? '; ' : ''}
              {changes.endpoints_removed.length ? `removed ${changes.endpoints_removed.length} endpoint(s)` : ''}
              {(changes.endpoints_added.length || changes.endpoints_removed.length) && changes.endpoint_states_changed.length ? '; ' : ''}
              {changes.endpoint_states_changed.length ? `state changed on ${changes.endpoint_states_changed.length} endpoint(s)` : ''}
              {(changes.endpoints_added.length || changes.endpoints_removed.length || changes.endpoint_states_changed.length) && changes.system_defaults_changed ? '; ' : ''}
              {changes.system_defaults_changed ? 'Windows system default changed' : ''}
              {!changes.endpoints_added.length && !changes.endpoints_removed.length && !changes.endpoint_states_changed.length && !changes.system_defaults_changed ? 'No endpoint/default changes observed' : ''}
            </p>
          )}
          {defaultChangeObserved && (
            <p className="text-xs text-amber-200">
              A system-default change was reported by Windows or observed between graph snapshots. Ozma cannot prevent or reverse this change, but you can review the current destination in{' '}
              <a
                href="ms-settings:sound"
                target="_blank"
                rel="noopener noreferrer"
                className="text-oz-accent underline underline-offset-2"
              >
                Windows Sound Settings
              </a>
              . Saved route policy remains unapplied; separately started or opted-in experimental relays may still be running and do not guarantee duplicate-free playback.
            </p>
          )}
          {changes?.notifications && (
            <div className="space-y-1 text-xs text-oz-muted">
              <p>
                Native MMDevice notifications: {changes.notifications.status.replaceAll('_', ' ')} · {changes.notifications.events.length} recent event(s) since the previous graph read · {changes.notifications.dropped_events} journal event(s) dropped cumulatively since service start.
                {changes.notifications.detail ? ` ${changes.notifications.detail}` : ''}
              </p>
              {changes.notifications.events.length > 0 && (
                <p>
                  Recent callbacks: {changes.notifications.events.slice(-5).map((event) => [
                    event.kind.replaceAll('_', ' '),
                    event.endpoint_id ?? (event.kind === 'default_changed' ? 'default cleared' : 'endpoint ID unavailable'),
                    event.direction,
                    event.role,
                    event.active == null ? null : (event.active ? 'active' : 'inactive'),
                  ].filter(Boolean).join(' · ')).join(' | ')}
                </p>
              )}
            </div>
          )}
          <p className="text-xs text-oz-muted">Snapshot differences are poll-based; native callback events are reported separately. Neither path enforces a device or route policy.</p>
        </div>
      )}

      {selectedGraphIsWindows && (
        <div className="rounded-lg border border-amber-400/20 bg-amber-400/5 px-4 py-3 space-y-2">
          <p className="text-sm font-medium text-amber-100">Experimental process relay</p>
          <p className="text-xs text-oz-muted">
            Relays use a transient PID and include its process tree. Session mute coverage polls every 500 ms, so new audio can play before mute and may be duplicated. Whether source mute affects process-loopback capture is unvalidated. This is not an applied or guaranteed route.
          </p>
          <div className="border-t border-white/5 pt-2 space-y-1">
            <p className="text-xs font-medium text-oz-text">
              Read-only preview · experimental · automatic reconciliation {routeReconciliationPreview?.automatic_reconciliation_enabled ? 'enabled for opted-in routes' : 'disabled'} · applies_routes: false
            </p>
            {routeReconciliationPreviewError && (
              <p className="text-xs text-red-300">{routeReconciliationPreviewError}</p>
            )}
            {!routeReconciliationPreview && !routeReconciliationPreviewError && (
              <p className="text-xs text-oz-muted">Refreshing preview…</p>
            )}
            {routeReconciliationPreview && (
              <div className="max-h-40 space-y-1 overflow-auto text-xs text-oz-muted">
                {routeReconciliationPreview.routes
                  .filter((decision) => !routeReconciliationPreview.mix_bus_routes.some((busRoute) => busRoute.saved_route_id === decision.saved_route_id))
                  .map((decision) => (
                  <p key={decision.saved_route_id}>
                    Route {decision.saved_route_id} · {decision.opted_in ? 'opted in' : 'manual only'} · {decision.action.replaceAll('_', ' ')} · preflight {decision.preflight_status?.replaceAll('_', ' ') ?? 'missing'} · relay eligibility {decision.relay_eligibility?.replaceAll('_', ' ') ?? 'missing'}
                    {decision.target_process_id != null ? ` · PID ${decision.target_process_id}` : ''}
                    {decision.endpoint_id ? ` · endpoint ${decision.endpoint_id}` : ''}
                    {decision.associated_relays.length
                      ? ` · relays ${decision.associated_relays.map((relay) => `${relay.relay_id} (group ${relay.capture_group_id}, ${relay.verified_application_id ? `verified ${relay.verified_application_id}` : 'raw PID'}, ${relay.origin}, ${relay.status}, PID ${relay.target_process_id}, endpoint ${relay.endpoint_id})`).join('; ')}`
                      : ''}
                    {' · '}{decision.detail}
                  </p>
                ))}
                {routeReconciliationPreview.mix_bus_routes.map((decision) => (
                  <p key={`mix-bus:${decision.saved_route_id}`}>
                    Mix bus route {decision.saved_route_id}{decision.bus_id ? ` · bus ${decision.bus_id}` : ''} · {decision.opted_in ? 'opted in' : 'manual only'} · {decision.action.replaceAll('_', ' ')} · {decision.eligible ? 'target eligible' : 'target unavailable'}
                    {decision.target_process_id != null ? ` · PID ${decision.target_process_id}` : ''}
                    {decision.endpoint_id ? ` · endpoint ${decision.endpoint_id}` : ''}
                    {' · '}{decision.detail} · experimental, unapplied, duplicate prevention not guaranteed
                  </p>
                ))}
                {routeReconciliationPreview.orphaned_relays.map((orphan) => (
                  <p key={`${orphan.saved_route_id}:${orphan.relay_id}`}>
                    Orphan relay {orphan.relay_id} · group {orphan.capture_group_id} · {orphan.origin} · saved route {orphan.saved_route_id} · {orphan.action.replaceAll('_', ' ')} · {orphan.relay_status} · PID {orphan.target_process_id} · endpoint {orphan.endpoint_id} · {orphan.detail}
                  </p>
                ))}
                {!routeReconciliationPreview.routes.length && !routeReconciliationPreview.mix_bus_routes.length && !routeReconciliationPreview.orphaned_relays.length && (
                  <p>No saved routes or orphaned associated relays to preview.</p>
                )}
              </div>
            )}
            <p className="text-xs text-oz-muted">The preview itself is read-only. Separately opted-in routes are reconciled by the experimental node worker.</p>
          </div>
        </div>
      )}

      {selectedGraphIsWindows && (
        <div className="rounded-lg border border-amber-400/20 bg-amber-400/5 px-4 py-3 space-y-3">
          <div>
            <h3 className="text-sm font-medium text-amber-100">Experimental speaker channel test</h3>
            <p className="mt-1 text-xs text-oz-muted">
              Explicit playback only, up to 5.8 seconds. Uses fixed −36 dBFS tones (200 ms per channel, 400 ms gaps; 500 ms leading/trailing silence), up to 8 channels. It does not change endpoint volume, default device, or speaker layout. Channel order is based on the driver mix-format mask and is not Windows-host qualified; acoustic level depends on the device and amplifier.
            </p>
          </div>
          <div className="flex flex-wrap items-end gap-2">
            <label className="flex min-w-64 flex-1 flex-col gap-1 text-xs text-oz-muted">
              Active render endpoint
              <select
                value={channelTestEndpointId}
                onChange={(event) => setChannelTestEndpointId(event.target.value)}
                disabled={channelTestPending || channelTest?.state === 'running' || channelTest?.state === 'starting'}
                className="rounded bg-white/10 px-2 py-2 text-sm text-oz-text disabled:opacity-50"
              >
                <option value="">Select an active output</option>
                {outputEndpoints.filter((endpoint) => endpoint.active).map((endpoint) => (
                  <option key={endpoint.id} value={endpoint.id}>{endpoint.name}</option>
                ))}
              </select>
            </label>
            {channelTest?.state === 'running' || channelTest?.state === 'starting' ? (
              <button
                type="button"
                onClick={() => void stopChannelTest()}
                disabled={channelTestPending}
                className="rounded bg-red-900/40 px-3 py-2 text-sm text-red-100 hover:bg-red-900/60 disabled:opacity-40"
              >
                Stop test
              </button>
            ) : (
              <button
                type="button"
                onClick={() => void startChannelTest()}
                disabled={!channelTestEndpointId || channelTestPending}
                className="rounded bg-white/10 px-3 py-2 text-sm text-oz-text hover:bg-white/20 disabled:opacity-40"
              >
                Start channel test
              </button>
            )}
          </div>
          {channelTest && (
            <div className="rounded bg-black/10 p-3 text-xs text-oz-muted space-y-1">
              <p>
                {channelTest.state.replaceAll('_', ' ')} · {endpoints.find((endpoint) => endpoint.id === channelTest.endpoint_id)?.name ?? channelTest.endpoint_id}
                {channelTest.channel_index != null && channelTest.channel_name
                  ? ` · ${channelTest.channel_index + 1}/${channelTest.channel_count}: ${channelTest.channel_name}`
                  : ''}
              </p>
              <p>Sequence: {channelTest.channels.join(' → ') || 'unavailable'}</p>
              <p>{channelTest.detail} Channel order qualified: {String(channelTest.channel_order_qualified)}.</p>
            </div>
          )}
          {channelTestError && <p className="text-xs text-red-300">{channelTestError}</p>}
        </div>
      )}

      <div className="space-y-2">
        <h3 className="text-sm font-medium text-oz-text">Audio endpoints</h3>
        {endpoints.length === 0 ? (
          <p className="text-sm text-oz-muted">No Core Audio endpoints found.</p>
        ) : (
          <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
            {endpoints.map((endpoint) => {
              const speakers = endpoint.native_channel_configuration?.speakers ?? []
              const mixFormat = endpoint.shared_mode_mix_format
              const mixRate = mixFormat
                ? (mixFormat.sample_rate_hz % 1000 === 0
                  ? `${mixFormat.sample_rate_hz / 1000} kHz`
                  : `${(mixFormat.sample_rate_hz / 1000).toFixed(1)} kHz`)
                : ''
              const mixTag = mixFormat?.format_tag === 1
                ? 'PCM'
                : mixFormat?.format_tag === 3
                  ? 'IEEE float'
                  : mixFormat?.format_tag === 0xfffe
                    ? 'WAVEFORMATEXTENSIBLE'
                    : mixFormat ? `WAVE tag 0x${mixFormat.format_tag.toString(16).padStart(4, '0')}` : ''
              const mixBits = mixFormat
                ? `${mixFormat.valid_bits_per_sample && mixFormat.valid_bits_per_sample !== mixFormat.bits_per_sample
                  ? `${mixFormat.valid_bits_per_sample} valid / `
                  : ''}${mixFormat.bits_per_sample} bit`
                : ''
              return (
                <article key={endpoint.id} className="bg-oz-surface rounded-xl p-4 border border-white/5">
                  <div className="flex items-start justify-between gap-3">
                    <div className="min-w-0">
                      <p className="text-sm font-medium text-oz-text truncate" title={endpoint.name}>{endpoint.name}</p>
                      <p className="text-xs text-oz-muted mt-1">
                        {endpoint.active ? 'Active' : 'Inactive'}
                        {endpoint.default_roles?.length ? ` · Default: ${endpoint.default_roles.join(', ')}` : ''}
                      </p>
                      <p className="text-xs text-oz-muted mt-1">
                        {endpoint.capabilities?.channel_configuration
                          ? `Native Windows speaker layout${speakers.length ? ` · ${speakers.join(', ')}` : ''}`
                          : 'Native channel layout unavailable'}
                      </p>
                      {mixFormat && (
                        <p
                          className="text-xs text-oz-muted mt-1"
                          title={`Current shared-mode mix format${mixFormat.channel_mask != null ? ` · channel mask 0x${mixFormat.channel_mask.toString(16)}` : ''}${mixFormat.sub_format_guid ? ` · subtype ${mixFormat.sub_format_guid}` : ''}`}
                        >
                          Current shared-mode mix · {mixFormat.channels} ch · {mixRate} · {mixBits} · {mixTag}
                          {mixFormat.channel_mask != null ? ` · mask 0x${mixFormat.channel_mask.toString(16)}` : ''}
                        </p>
                      )}
                      {endpoint.meter && (
                        <div className="mt-3 space-y-2" aria-label="Windows endpoint peak meter">
                          {endpoint.meter.status === 'available' && typeof endpoint.meter.overall_peak === 'number' ? (
                            <>
                              <p className="text-xs text-oz-text">
                                Endpoint peak: {(endpoint.meter.overall_peak * 100).toFixed(1)}% ({endpointPeakDbfs(endpoint.meter.overall_peak)})
                                {' · '}{endpoint.meter.hardware_meter_supported === true ? 'Hardware meter' : endpoint.meter.hardware_meter_supported === false ? 'Software meter' : 'Meter type unknown'}
                              </p>
                              <div className="space-y-1">
                                {(endpoint.meter.channel_peaks ?? []).map((peak, index) => (
                                  <div key={index} className="flex items-center gap-2 text-[10px] text-oz-muted">
                                    <span className="w-16 shrink-0">Channel {index + 1}</span>
                                    <div className="h-1.5 flex-1 rounded bg-white/10 overflow-hidden">
                                      <div className="h-full bg-oz-accent" style={{ width: `${Math.max(0, Math.min(1, peak)) * 100}%` }} />
                                    </div>
                                    <span className="w-20 text-right">{endpointPeakDbfs(peak)}</span>
                                  </div>
                                ))}
                              </div>
                              <p className="text-[10px] leading-relaxed text-oz-muted">
                                Windows peak from the previous metering period. Render peaks are before endpoint volume attenuation and do not measure electrical or acoustic output; software meters may report zero in exclusive mode.
                              </p>
                            </>
                          ) : (
                            <p className="text-xs text-oz-muted">
                              Endpoint peak meter {endpoint.meter.status === 'unsupported' ? 'unsupported' : 'unavailable'}
                              {endpoint.meter.detail ? ` · ${endpoint.meter.detail}` : ''}
                            </p>
                          )}
                        </div>
                      )}
                    </div>
                    <span className="shrink-0 rounded bg-white/10 px-2 py-1 text-[10px] uppercase text-oz-muted">
                      {endpoint.direction}
                    </span>
                  </div>
                  {(endpoint.capabilities?.volume || endpoint.capabilities?.mute) && (
                    <WindowsVolumeControls
                      nodeId={selectedNodeId}
                      id={endpoint.id}
                      title="Endpoint master controls"
                      kind="endpoint"
                      canVolume={Boolean(endpoint.capabilities?.volume)}
                      canMute={Boolean(endpoint.capabilities?.mute)}
                    />
                  )}
                  {endpoint.capabilities?.channel_configuration && (
                    <WindowsNativeChannelConfigurationControls
                      nodeId={selectedNodeId}
                      endpointId={endpoint.id}
                      initialConfiguration={endpoint.native_channel_configuration ?? null}
                      savedProfileMask={intentDocument?.endpoint_layouts?.find((profile) => profile.endpoint_id === endpoint.id)?.channel_mask ?? null}
                      onProfileSaved={async () => {
                        const query = new URLSearchParams({ node_id: selectedNodeId })
                        const response = await windowsAudioJson<{ document: AudioIntentDocument }>(`/audio/routing-intent?${query}`)
                        setIntentDocument(response.document)
                      }}
                    />
                  )}
                </article>
              )
            })}
          </div>
        )}
      </div>

      <div className="space-y-2">
        <h3 className="text-sm font-medium text-oz-text">Application audio sessions</h3>
        {relayError && <p className="text-xs text-red-300">Experimental relay: {relayError}</p>}
        {streams.length === 0 ? (
          <p className="text-sm text-oz-muted">No application sessions found.</p>
        ) : (
          <div className="space-y-2">
            {visibleStreams.map((stream) => (
              <article key={stream.id} className="bg-oz-surface rounded-xl p-4 border border-white/5">
                <div className="flex items-start justify-between gap-3">
                  <div className="min-w-0">
                    <p className="text-sm font-medium text-oz-text truncate" title={stream.application_id}>{stream.name}</p>
                    <p className="text-xs text-oz-muted mt-1">
                      {stream.direction} · {stream.runtime?.status ?? 'unknown'}
                      {stream.endpoint_id ? ` · ${stream.endpoint_id}` : ''}
                    </p>
                    {stream.process_id != null && (
                      <p className="text-xs text-oz-muted mt-1">
                        Live Windows PID: {stream.process_id} · transient and may be reused; use application identity for durable matching
                      </p>
                    )}
                  </div>
                  <span className="shrink-0 text-[10px] text-oz-muted">{stream.application_id}</span>
                </div>
                {(stream.capabilities?.volume || stream.capabilities?.mute) && (
                  <WindowsVolumeControls
                    nodeId={selectedNodeId}
                    id={stream.id}
                    title="Session controls"
                    kind="stream"
                    canVolume={Boolean(stream.capabilities?.volume)}
                    canMute={Boolean(stream.capabilities?.mute)}
                    lazy
                  />
                )}
                {stream.direction === 'source' && stream.process_id != null && (
                  <WindowsProcessRelayControls
                    processId={stream.process_id}
                    outputEndpoints={outputEndpoints}
                    relays={processRelays.filter((relay) => relay.target_process_id === stream.process_id)}
                    selectedEndpointId={relayEndpointByPid[String(stream.process_id)] ?? outputEndpoints[0]?.id ?? ''}
                    pending={relayActionPending}
                    onEndpointChange={(endpointId) => setRelayEndpointByPid((current) => ({
                      ...current,
                      [String(stream.process_id)]: endpointId,
                    }))}
                    onStart={(endpointId) => void startProcessRelay(stream.process_id!, endpointId)}
                    onStop={(routeId) => void stopProcessRelay(routeId)}
                  />
                )}
              </article>
            ))}
            {(truncated || streams.length > visibleStreams.length) && (
              <p className="text-xs text-oz-muted">
                Showing {visibleStreams.length} of {streams.length} sessions{truncated ? ' (inventory limit reached)' : ''}.
              </p>
            )}
          </div>
        )}
      </div>

      <div className="space-y-3 rounded-lg border border-white/5 bg-oz-surface p-4">
        <div>
          <h3 className="text-sm font-medium text-oz-text">Saved routes and mix buses</h3>
          <p className="mt-1 text-xs text-oz-muted">
            These are durable saved intent; applies_routes: false means normal route policy is not enforced. Separately started or opted-in experimental relays can process supported app or bus sources, but playback may be duplicated. Session IDs and PIDs are never used as durable matchers.
          </p>
        </div>
        {intentLoading && <p className="text-xs text-oz-muted">Loading saved route intent…</p>}
        {intentError && <p className="text-xs text-red-300">{intentError}</p>}
        {intentDocument && (
          <>
            <WindowsMixBusEditor
              document={intentDocument}
              endpoints={outputEndpoints}
              disabled={intentSaving || intentLoading}
              onSave={saveIntentDocument}
            />
            <div className="rounded bg-black/10 p-3 space-y-2">
              <label className="flex flex-col gap-1 text-xs text-oz-muted sm:max-w-sm">
                Desired default-device policy
                <select
                  value={intentDocument.default_policy}
                  onChange={(event) => void saveIntentDocument({
                    ...intentDocument,
                    default_policy: event.target.value as AudioIntentDocument['default_policy'],
                  })}
                  disabled={intentSaving}
                  className="rounded bg-white/10 px-2 py-2 text-sm text-oz-text disabled:opacity-50"
                >
                  <option value="follow_system">Follow Windows system defaults</option>
                  <option value="keep_selected_routes">Keep selected routes</option>
                </select>
              </label>
              <p className="text-xs text-oz-muted">
                Observed system output: {observedOutputName ?? observedOutputId ?? 'Unavailable'} · policy status: {graph?.defaults.status.replaceAll('_', ' ') ?? 'unavailable'}
              </p>
              {intentDocument.default_policy === 'keep_selected_routes'
                && intentDocument.selected_output_id
                && graph?.defaults.policy === 'keep_selected_routes'
                && graph.defaults.selected_output_id === intentDocument.selected_output_id
                && graph.defaults.status === 'observed_system_change' && (
                  <p className="text-xs text-amber-200">
                    Windows changed its system default output. Ozma detected the change and retained your selected endpoint, but cannot enforce this route yet; existing app streams may now use the Windows default. Reconnect or select an available endpoint if needed, and use{' '}
                    <a
                      href="ms-settings:sound"
                      target="_blank"
                      rel="noopener noreferrer"
                      className="text-oz-accent underline underline-offset-2"
                    >
                      Windows Sound Settings
                    </a>{' '}
                    to restore the system default manually.
                  </p>
                )}
              <label className="flex flex-col gap-1 text-xs text-oz-muted sm:max-w-sm">
                Desired selected output
                <select
                  value={intentDocument.selected_output_id ?? ''}
                  onChange={(event) => void saveIntentDocument({
                    ...intentDocument,
                    selected_output_id: event.target.value || null,
                  })}
                  disabled={intentSaving || intentDocument.default_policy !== 'keep_selected_routes'}
                  className="rounded bg-white/10 px-2 py-2 text-sm text-oz-text disabled:opacity-50"
                >
                  <option value="">Choose an output endpoint</option>
                  {outputEndpoints.map((endpoint) => (
                    <option key={endpoint.id} value={endpoint.id}>{endpoint.name}</option>
                  ))}
                  {intentDocument.selected_output_id
                    && !outputEndpoints.some((endpoint) => endpoint.id === intentDocument.selected_output_id)
                    && <option value={intentDocument.selected_output_id}>
                      {intentDocument.selected_output_id} ({graph?.defaults.selected_output_present === true
                        ? 'present outside listed inventory'
                        : graph?.defaults.selected_output_present === false
                          ? 'not currently present'
                          : 'presence unknown'})
                    </option>}
                </select>
              </label>
              <p className="text-xs text-oz-muted">
                Desired endpoint state: {!intentDocument.selected_output_id
                  ? 'No endpoint selected'
                  : graph?.defaults.selected_output_present === true
                    ? (graph.defaults.selected_output_active ? 'Present and active' : 'Present but inactive')
                    : graph?.defaults.selected_output_present === false
                      ? 'Missing; saved selection is retained'
                      : 'Unknown; endpoint inventory is incomplete'}
                {intentDocument.default_policy !== 'keep_selected_routes' ? ' · Choose Keep selected routes to edit this target' : ''}
              </p>
              {intentDocument.default_policy === 'keep_selected_routes'
                && graph?.defaults.policy === 'keep_selected_routes'
                && intentDocument.selected_output_id
                && graph.defaults.selected_output_id === intentDocument.selected_output_id
                && graph.defaults.selected_output_present === false && (
                  <p className="text-xs text-amber-200">
                    The saved output is currently disconnected. Ozma keeps its endpoint ID, but Windows may use another default and existing apps are not redirected. Reconnect the device or choose an available replacement above. For manual recovery, open{' '}
                    <a
                      href="ms-settings:sound"
                      target="_blank"
                      rel="noopener noreferrer"
                      className="text-oz-accent underline underline-offset-2"
                    >
                      Windows Sound Settings
                    </a>
                    {' '}or{' '}
                    <a
                      href="ms-settings:apps-volume"
                      target="_blank"
                      rel="noopener noreferrer"
                      className="text-oz-accent underline underline-offset-2"
                    >
                      Windows Volume Mixer
                    </a>
                    .
                  </p>
                )}
              {intentDocument.default_policy === 'keep_selected_routes'
                && graph?.defaults.policy === 'keep_selected_routes'
                && intentDocument.selected_output_id
                && graph.defaults.selected_output_id === intentDocument.selected_output_id
                && graph.defaults.selected_output_present == null && (
                  <p className="text-xs text-amber-200">
                    Windows endpoint inventory is incomplete, so Ozma cannot confirm whether the saved output is available. The selection is retained; choose a fallback only after checking the endpoint list.
                  </p>
                )}
              {intentDocument.default_policy === 'keep_selected_routes'
                && graph?.defaults.policy === 'keep_selected_routes'
                && intentDocument.selected_output_id
                && graph.defaults.selected_output_id === intentDocument.selected_output_id
                && graph.defaults.selected_output_present === true
                && graph.defaults.selected_output_active === true
                && graph.defaults.system_output_id !== intentDocument.selected_output_id && (
                  <p className="text-xs text-oz-muted">
                    Ozma stores this selected output but does not change the Windows default. You can choose it manually in Windows Sound Settings:{' '}
                    <a
                      href="ms-settings:sound"
                      target="_blank"
                      rel="noopener noreferrer"
                      className="text-oz-accent underline underline-offset-2"
                    >
                      Open Windows Sound Settings
                    </a>
                    .
                  </p>
                )}
              <p className="text-xs text-oz-muted">
                This default-device policy is saved intent only. Ozma does not change Windows defaults or enforce this selection after hot-plug. Experimental relays operate separately and do not enforce the policy or guarantee duplicate-free playback.
              </p>
            </div>
            <div className="space-y-2">
              <div>
                <h4 className="text-xs font-medium text-oz-text">App → physical/virtual output intent matrix</h4>
                <p className="mt-1 text-xs text-oz-muted">
                  Toggle a cell to save or disable a durable app/output intent. Dormant apps can be added by an explicit full executable path; they stay application missing in preflight until Windows reports a matching stream. Saving a cell does not start a relay or enforce Windows routing; eligible experimental relays are started separately.
                </p>
              </div>
              {matrixApplications.length === 0 || matrixOutputEndpoints.length === 0 ? (
                <p className="text-xs text-oz-muted">
                  The matrix needs a stable app identity or saved app Plumb and at least one physical or virtual output endpoint.
                </p>
              ) : (
                <div className="overflow-x-auto rounded border border-white/5">
                  <table className="min-w-full border-collapse text-left text-xs">
                    <thead className="bg-black/10">
                      <tr>
                        <th className="sticky left-0 min-w-48 bg-oz-surface px-3 py-2 font-medium text-oz-muted">Application</th>
                        {visibleMatrixEndpoints.map((endpoint) => (
                          <th key={endpoint.id} className="min-w-36 px-3 py-2 font-medium text-oz-muted" title={endpoint.id}>
                            {endpoint.name}{endpoint.active ? '' : ' · inactive'}
                          </th>
                        ))}
                      </tr>
                    </thead>
                    <tbody>
                      {visibleMatrixApplications.map((app) => {
                        const appPlumbs = intentDocument.plumbs.filter((plumb) =>
                          plumb.kind === 'application' && plumb.matching.application_id === app.applicationId
                        )
                        return (
                          <tr key={app.applicationId} className="border-t border-white/5">
                            <th className="sticky left-0 bg-oz-surface px-3 py-2 font-medium text-oz-text" title={app.applicationId}>
                              <span className="block">{app.name}</span>
                              <span className="block max-w-56 truncate text-[10px] font-normal text-oz-muted">
                                {app.applicationId} · {app.streams.length === 0
                                  ? 'Dormant · no current stream'
                                  : `${app.streams.length} session${app.streams.length === 1 ? '' : 's'}`}
                              </span>
                              {app.streams.length > 0 && (
                                <a
                                  href="ms-settings:apps-volume"
                                  target="_blank"
                                  rel="noopener noreferrer"
                                  className="mt-1 inline-block text-[10px] font-normal text-oz-accent underline underline-offset-2"
                                >
                                  Windows Volume Mixer
                                </a>
                              )}
                            </th>
                            {visibleMatrixEndpoints.map((endpoint) => {
                              const endpointPlumbs = intentDocument.plumbs.filter((plumb) =>
                                (plumb.kind === (endpoint.kind === 'virtual' ? 'virtual_device' : 'physical_device'))
                                && plumb.matching.device?.stable_id === endpoint.id
                              )
                              const appPlumbIds = new Set(appPlumbs.map((plumb) => plumb.id))
                              const endpointPlumbIds = new Set(endpointPlumbs.map((plumb) => plumb.id))
                              const matchingRoutes = intentDocument.routes.filter((route) =>
                                appPlumbIds.has(route.source_id) && endpointPlumbIds.has(route.destination_id)
                              )
                              const route = matchingRoutes.find((item) => item.enabled) ?? matchingRoutes[0]
                              const enabled = matchingRoutes.some((item) => item.enabled)
                              const preflight = route ? preflightByRouteId.get(route.id) : undefined
                              const dormantLabel = app.streams.length === 0 ? 'Dormant · ' : ''
                              const cellLabel = `${dormantLabel}${enabled ? 'Intent saved · policy not applied' : route ? 'Disabled intent' : 'Not saved'}`
                              const detail = preflight
                                ? `${preflight.status.replaceAll('_', ' ')}: ${preflight.detail}`
                                : routePreflightLoading ? 'Refreshing route preflight' : 'No route preflight available'
                              return (
                                <td key={endpoint.id} className="px-2 py-2 align-top">
                                  <button
                                    type="button"
                                    aria-label={`${enabled ? 'Disable' : 'Save'} ${app.streams.length === 0 ? 'dormant ' : ''}saved route for ${app.name} to ${endpoint.name}`}
                                    aria-pressed={enabled}
                                    title={detail}
                                    onClick={() => void setIntentRoute(
                                      app.applicationId,
                                      app.name,
                                      endpoint.id,
                                      endpoint.name,
                                      endpoint.kind,
                                      !enabled,
                                    )}
                                    disabled={intentSaving}
                                    className={`w-full rounded px-2 py-2 text-left disabled:opacity-40 ${enabled ? 'bg-emerald-900/30 text-emerald-200' : 'bg-white/5 text-oz-muted hover:bg-white/10'}`}
                                  >
                                    <span className="block">{cellLabel}</span>
                                    <span className="mt-1 block max-w-44 truncate text-[10px] opacity-80">{detail}</span>
                                  </button>
                                </td>
                              )
                            })}
                          </tr>
                        )
                      })}
                    </tbody>
                  </table>
                </div>
              )}
              {(matrixApplications.length > visibleMatrixApplications.length
                || matrixOutputEndpoints.length > visibleMatrixEndpoints.length) && (
                <p className="text-xs text-oz-muted">
                  Matrix is bounded to {visibleMatrixApplications.length} of {matrixApplications.length} applications and {visibleMatrixEndpoints.length} of {matrixOutputEndpoints.length} physical/virtual outputs.
                </p>
              )}
              {graph?.truncated && (
                <p className="text-xs text-amber-200">
                  The node graph inventory is truncated; additional apps or outputs may be absent from this matrix.
                </p>
              )}
            </div>
            <div className="flex flex-col gap-2 sm:flex-row sm:items-end">
              <label className="flex flex-1 flex-col gap-1 text-xs text-oz-muted">
                Current app session
                <select
                  value={selectedIntentStreamId}
                  onChange={(event) => setSelectedIntentStreamId(event.target.value)}
                  className="rounded bg-white/10 px-2 py-2 text-sm text-oz-text"
                >
                  <option value="">Select an app</option>
                  {intentStreams.map((stream) => (
                    <option key={stream.id} value={stream.id}>
                      {stream.name} — {stream.application_user_model_id ?? stream.application_id}
                    </option>
                  ))}
                </select>
              </label>
              <p className="text-xs text-oz-muted">
                Packaged apps save their exact Windows AUMID as the route identity; other apps use the stable executable identity.
              </p>
              <label className="flex flex-1 flex-col gap-1 text-xs text-oz-muted">
                Output endpoint
                <select
                  value={selectedIntentEndpointId}
                  onChange={(event) => setSelectedIntentEndpointId(event.target.value)}
                  className="rounded bg-white/10 px-2 py-2 text-sm text-oz-text"
                >
                  <option value="">Select an output</option>
                  {outputEndpoints.map((endpoint) => (
                    <option key={endpoint.id} value={endpoint.id}>{endpoint.name}</option>
                  ))}
                </select>
              </label>
              <button
                onClick={() => void addIntentRoute()}
                disabled={intentSaving || !intentDocument || !selectedIntentStreamId || !selectedIntentEndpointId}
                className="rounded bg-white/10 px-3 py-2 text-sm text-oz-text hover:bg-white/20 disabled:opacity-40"
              >
                Save route intent
              </button>
            </div>
            <div className="flex flex-col gap-2 sm:flex-row sm:items-end">
              <label className="flex flex-1 flex-col gap-1 text-xs text-oz-muted">
                Dormant Windows executable path
                <input
                  type="text"
                  value={dormantExecutablePath}
                  onChange={(event) => setDormantExecutablePath(event.target.value)}
                  placeholder="C:\\Program Files\\Player\\player.exe"
                  maxLength={508}
                  autoComplete="off"
                  spellCheck={false}
                  className="rounded bg-white/10 px-2 py-2 text-sm text-oz-text"
                />
                <span>Stores an explicit `exe:&lt;lowercase full path&gt;` identity; no process is launched or inferred by name.</span>
                {dormantExecutablePath && dormantPathValidation.error && (
                  <span className="text-amber-200">{dormantPathValidation.error}</span>
                )}
              </label>
              <button
                type="button"
                onClick={() => void addDormantIntentRoute()}
                disabled={intentSaving || !intentDocument || !selectedIntentEndpointId || !dormantPathValidation.applicationId}
                className="rounded bg-white/10 px-3 py-2 text-sm text-oz-text hover:bg-white/20 disabled:opacity-40"
              >
                Save dormant app route
              </button>
            </div>
            {intentStreams.length === 0 && (
              <p className="text-xs text-oz-muted">No live app session with a stable identity is available. You can still add a dormant app above by entering its full executable path; unknown session IDs cannot be saved as app matchers.</p>
            )}
            {outputEndpoints.length === 0 && (
              <p className="text-xs text-oz-muted">No output endpoints are currently available.</p>
            )}
            {intentSaving && <p className="text-xs text-oz-muted">Saving route intent…</p>}
            {routeControlsNotice && <p className="text-xs text-oz-muted">{routeControlsNotice}</p>}
            {intentDocument.routes.length === 0 ? (
              <p className="text-xs text-oz-muted">No saved app or bus output route intents.</p>
            ) : (
              <ul className="space-y-2">
                {intentDocument.routes.map((route) => {
                  const source = intentDocument.plumbs.find((plumb) => plumb.id === route.source_id)
                  const destination = intentDocument.plumbs.find((plumb) => plumb.id === route.destination_id)
                  const preflight = preflightByRouteId.get(route.id)
                  const endpointName = preflight?.endpoint_id
                    ? endpoints.find((endpoint) => endpoint.id === preflight.endpoint_id)?.name
                    : undefined
                  return (
                    <li key={route.id} className="rounded bg-black/10 px-3 py-2">
                      <div className="flex items-center justify-between gap-3">
                        <span className="min-w-0 text-xs text-oz-text">
                          {source?.name ?? route.source_id} → {destination?.name ?? route.destination_id}
                          <span className="ml-2 text-oz-muted">{route.enabled ? 'Intent saved · policy not applied' : 'Disabled intent'}</span>
                        </span>
                        <button
                          onClick={() => void removeIntentRoute(route.id)}
                          disabled={intentSaving}
                          className="shrink-0 rounded bg-white/10 px-2 py-1 text-xs text-oz-text hover:bg-white/20 disabled:opacity-40"
                        >
                          Remove
                        </button>
                      </div>
                      {source?.kind !== 'mix_bus' && <label className="mt-2 flex items-start gap-2 text-xs text-oz-muted">
                        <input
                          type="checkbox"
                          checked={route.experimental_auto_reconcile}
                          disabled={intentSaving}
                          onChange={(event) => {
                            const enabled = event.target.checked
                            void saveIntentDocument({
                              ...intentDocument,
                              routes: intentDocument.routes.map((item) => item.id === route.id
                                ? {
                                    ...item,
                                    experimental_auto_reconcile: enabled,
                                    enabled: enabled ? true : item.enabled,
                                  }
                                : item),
                            })
                          }}
                          className="mt-0.5"
                        />
                        <span>
                          Enable experimental automatic relay reconciliation (default off). Enabling also enables this saved route. This may duplicate audio and does not apply a Windows route or guarantee acoustic output. Manually stopping an automatic relay will restart it on the next reconciliation cycle until this opt-in is turned off.
                        </span>
                      </label>}
                      {source?.kind !== 'mix_bus' && <WindowsSavedRouteControls
                        route={route}
                        disabled={intentSaving || relayActionPending}
                        onSave={(routeId, gainMillidb, muted, channelMap) => void saveSavedRouteControls(routeId, gainMillidb, muted, channelMap)}
                      />}
                      {source?.kind !== 'mix_bus' && <WindowsSavedRouteRelay
                        route={route}
                        preflight={preflight}
                        endpointName={endpointName}
                        preflightLoading={routePreflightLoading}
                        preflightError={routePreflightError}
                        relays={processRelays}
                        activeRelayCount={activeRelayCount}
                        pending={relayActionPending}
                        onStart={(routeId) => void startSavedRouteRelay(routeId)}
                        onStop={(relayId) => void stopProcessRelay(relayId)}
                      />}
                      {source?.kind === 'mix_bus' && <WindowsSavedMixBusRelay
                        route={route}
                        relays={processRelays}
                        pending={relayActionPending}
                        onStart={(routeId) => void startSavedRouteRelay(routeId)}
                        onStop={(relayId) => void stopProcessRelay(relayId)}
                      />}
                    </li>
                  )
                })}
              </ul>
            )}
          </>
        )}
      </div>

      <div className="space-y-2">
        <h3 className="text-sm font-medium text-oz-text">Media sessions</h3>
        {mediaError && <p className="text-xs text-red-300">{mediaError}</p>}
        {mediaNotice && <p className="text-xs text-oz-muted">{mediaNotice}</p>}
        {mediaSessions.length === 0 ? (
          <p className="text-sm text-oz-muted">No cooperating media sessions found.</p>
        ) : (
          <div className="space-y-2">
            {mediaSessions.map((session) => {
              const title = session.title || session.application_id || 'Media session'
              const capabilities = session.capabilities ?? {}
              const identityMatchedStreams = session.application_id
                ? streams.filter((stream) => session.matched_stream_ids?.includes(stream.id))
                : []
              const associatedPlumbs = session.application_id
                ? (intentDocument?.plumbs ?? []).filter((plumb) =>
                    plumb.kind === 'application' && (
                      plumb.matching.application_id === session.application_id
                      || plumb.matching.media_application_id === session.application_id
                      || identityMatchedStreams.some((stream) => {
                        const executableIdentity = plumb.matching.executable_path
                          ? `exe:${plumb.matching.executable_path.toLowerCase()}`
                          : null
                        return stream.application_id === plumb.matching.application_id
                          || stream.application_id.toLowerCase() === executableIdentity
                      })
                    ),
                  )
                : []
              const associatedStreams = session.application_id
                ? streams.filter((stream) => identityMatchedStreams.includes(stream)
                  || associatedPlumbs.some((plumb) => {
                    const executableIdentity = plumb.matching.executable_path
                      ? `exe:${plumb.matching.executable_path.toLowerCase()}`
                      : null
                    return stream.application_id === plumb.matching.application_id
                      || stream.application_id.toLowerCase() === executableIdentity
                  }))
                : []
              return (
                <article key={session.id} className="bg-oz-surface rounded-xl p-4 border border-white/5 flex flex-col sm:flex-row sm:items-center justify-between gap-3">
                  <div className="flex min-w-0 items-start gap-3">
                    <WindowsMediaArtwork
                      nodeId={selectedNodeId}
                      sessionId={session.id}
                      available={artworkSessionIds.has(session.id)}
                      cacheKey={`${session.title ?? ''}\u0000${session.artist ?? ''}\u0000${session.album ?? ''}`}
                    />
                    <div className="min-w-0">
                      <p className="text-sm font-medium text-oz-text truncate">{title}</p>
                      <p className="text-xs text-oz-muted mt-1">
                        {[session.artist, session.album, session.playback_state].filter(Boolean).join(' · ') || 'State unavailable'}
                      </p>
                      <p className="text-xs text-oz-muted mt-1" title={session.application_id ?? 'Windows did not provide an application identity'}>
                        {associatedStreams.length > 0
                          ? `Audio app${identityMatchedStreams.length > 0 ? ' (exact Windows identity)' : ''}: ${associatedStreams.map((stream) => `${stream.name} (${stream.direction})`).join(', ')}`
                          : associatedPlumbs.length > 0
                            ? `Saved app route: ${associatedPlumbs.map((plumb) => plumb.name || plumb.id).join(', ')} · no live audio stream`
                            : session.application_id
                              ? 'No audio app match by Windows application identity'
                              : 'Windows did not provide an app identity for audio matching'}
                      </p>
                      {session.application_id && intentDocument && (
                        <label className="mt-2 flex items-center gap-2 text-xs text-oz-muted">
                          Associate media identity with app route (does not route audio)
                          <select
                            aria-label={`Associate ${title} with an app route`}
                            className="rounded bg-white/10 px-2 py-1 text-oz-text"
                            value={intentDocument.plumbs.find((plumb) =>
                              plumb.kind === 'application'
                              && plumb.matching.media_application_id === session.application_id,
                            )?.id ?? ''}
                            disabled={intentSaving}
                            onChange={(event) => {
                              const selectedPlumbId = event.target.value
                              const nextDocument = {
                                ...intentDocument,
                                plumbs: intentDocument.plumbs.map((plumb) => {
                                  if (plumb.kind !== 'application') return plumb
                                  if (plumb.matching.media_application_id !== session.application_id
                                    && plumb.id !== selectedPlumbId) return plumb
                                  return {
                                    ...plumb,
                                    matching: {
                                      ...plumb.matching,
                                      media_application_id: plumb.id === selectedPlumbId
                                        ? session.application_id
                                        : null,
                                    },
                                  }
                                }),
                              }
                              void saveIntentDocument(nextDocument)
                            }}
                          >
                            <option value="">No manual association</option>
                            {intentDocument.plumbs.filter((plumb) => plumb.kind === 'application').map((plumb) => (
                              <option key={plumb.id} value={plumb.id}>{plumb.name || plumb.id}</option>
                            ))}
                          </select>
                        </label>
                      )}
                      <WindowsMediaSeekControl
                        session={session}
                        disabled={mediaSeekPending}
                        onSeek={(sessionId, positionMs, startMs) => void sendMediaSeek(sessionId, positionMs, startMs)}
                      />
                    </div>
                  </div>
                  <div className="flex flex-wrap gap-2">
                    {session.capabilities_available &&
                      (['play', 'pause', 'toggle_play_pause', 'next', 'previous'] as const).map((action) =>
                      capabilities[action] ? (
                        <button
                          key={action}
                          onClick={() => void sendMediaAction(session.id, action)}
                          className="px-2.5 py-1 rounded bg-white/10 hover:bg-white/20 text-xs capitalize text-oz-text"
                        >
                          {action === 'toggle_play_pause' ? 'Play/Pause' : action}
                        </button>
                      ) : null
                    )}
                    {!session.capabilities_available && <span className="text-xs text-oz-muted">Controls unavailable</span>}
                  </div>
                </article>
              )
            })}
          </div>
        )}
      </div>
      </>
      )}
    </section>
  )
}

function useAudioData() {
  const [pwNodes, setPwNodes] = useState<Record<string, PipeWireNode>>({})
  const [links, setLinks] = useState<AudioLink[]>([])
  const [vbanNodes, setVbanNodes] = useState<VBANNodeInfo[]>([])
  const [audioNodes, setAudioNodes] = useState<NodeInfo[]>([])
  const [activeNodeId, setActiveNodeId] = useState<string | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)

  const refresh = useCallback(async () => {
    const [nodesResult, routesResult, allNodesResult] = await Promise.allSettled([
      apiFetch(`${API}/audio/nodes`),
      apiFetch(`${API}/audio/routes`),
      apiFetch(`${API}/nodes`),
    ])

    const errors: string[] = []
    const readJson = async (result: PromiseSettledResult<Response>) => {
      if (result.status !== 'fulfilled' || !result.value.ok) return null
      try {
        return await result.value.json()
      } catch {
        return null
      }
    }
    const [nodesData, routesData, allNodesData] = await Promise.all([
      readJson(nodesResult),
      readJson(routesResult),
      readJson(allNodesResult),
    ])

    if (nodesData) {
      setPwNodes(nodesData.nodes ?? {})
    } else {
      setPwNodes({})
      errors.push('PipeWire audio nodes unavailable')
    }
    if (routesData) {
      const rawRoutes: Array<{ from: string | null; to: string | null; link_id: number | null }> =
        routesData.routes ?? []
      setLinks(rawRoutes)
    } else {
      setLinks([])
      errors.push('PipeWire audio routes unavailable')
    }
    if (allNodesData) {
      const nodeList: NodeInfo[] = allNodesData.nodes ?? []
      setAudioNodes(nodeList)
      setActiveNodeId(allNodesData.active_node_id ?? null)
      setVbanNodes(
        nodeList.map((n) => ({
          node_id: n.id,
          host: n.host,
          port: n.audio_vban_port ?? null,
          enabled: !!n.audio_vban_port,
        }))
      )
    } else {
      setAudioNodes([])
      setActiveNodeId(null)
      setVbanNodes([])
      errors.push('Registered audio nodes unavailable')
    }
    setError(errors.length ? errors.join('; ') : null)
    setLoading(false)
  }, [])

  useEffect(() => {
    refresh()
    const id = setInterval(refresh, 5000)
    return () => clearInterval(id)
  }, [refresh])

  return { pwNodes, links, vbanNodes, audioNodes, activeNodeId, loading, error, refresh }
}

// ── Volume card ────────────────────────────────────────────────────────────

function VolumeCard({
  node,
  onVolumeChange,
  onMuteToggle,
}: {
  node: PipeWireNode
  onVolumeChange: (name: string, vol: number) => void
  onMuteToggle: (name: string, mute: boolean) => void
}) {
  const label = node.nick || node.name
  const isSink = node.media_class?.toLowerCase().includes('sink')
  const isSource = node.media_class?.toLowerCase().includes('source')
  const typeLabel = isSink ? 'Sink' : isSource ? 'Source' : 'Node'
  const typeColor = isSink
    ? 'bg-blue-900/40 text-blue-300'
    : isSource
    ? 'bg-purple-900/40 text-purple-300'
    : 'bg-gray-700 text-gray-300'

  return (
    <div className="bg-oz-surface rounded-xl p-4 flex flex-col gap-3 border border-white/5">
      <div className="flex items-center justify-between gap-2">
        <div className="min-w-0">
          <p className="text-sm font-medium text-oz-text truncate" title={node.name}>
            {label}
          </p>
          <span className={`text-xs px-1.5 py-0.5 rounded ${typeColor}`}>{typeLabel}</span>
        </div>
        <button
          onClick={() => onMuteToggle(node.name, !node.mute)}
          className={`shrink-0 w-8 h-8 rounded-lg flex items-center justify-center transition-colors ${
            node.mute
              ? 'bg-red-600/80 hover:bg-red-600 text-white'
              : 'bg-white/10 hover:bg-white/20 text-oz-text'
          }`}
          title={node.mute ? 'Unmute' : 'Mute'}
        >
          {node.mute ? (
            <svg className="w-4 h-4" fill="none" viewBox="0 0 24 24" stroke="currentColor">
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2}
                d="M5.586 15H4a1 1 0 01-1-1v-4a1 1 0 011-1h1.586l4.707-4.707C10.923 3.663 12 4.109 12 5v14c0 .891-1.077 1.337-1.707.707L5.586 15z" />
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2}
                d="M17 14l2-2m0 0l2-2m-2 2l-2-2m2 2l2 2" />
            </svg>
          ) : (
            <svg className="w-4 h-4" fill="none" viewBox="0 0 24 24" stroke="currentColor">
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2}
                d="M15.536 8.464a5 5 0 010 7.072M12 6v12m-3.536-9.536a5 5 0 000 7.072M5.586 15H4a1 1 0 01-1-1v-4a1 1 0 011-1h1.586l4.707-4.707C10.923 3.663 12 4.109 12 5v14c0 .891-1.077 1.337-1.707.707L5.586 15z" />
            </svg>
          )}
        </button>
      </div>

      <div className="flex items-center gap-2">
        <input
          type="range"
          min={0}
          max={1.5}
          step={0.01}
          value={node.mute ? 0 : node.volume}
          disabled={node.mute}
          onChange={(e) => onVolumeChange(node.name, parseFloat(e.target.value))}
          className="flex-1 accent-oz-accent disabled:opacity-40"
        />
        <span className="text-xs text-oz-muted w-10 text-right tabular-nums">
          {node.mute ? 'muted' : `${Math.round(node.volume * 100)}%`}
        </span>
      </div>
    </div>
  )
}

// ── VBAN row ───────────────────────────────────────────────────────────────

function VBANRow({
  info,
  onToggle,
  onPortChange,
}: {
  info: VBANNodeInfo
  onToggle: (nodeId: string, enabled: boolean, port: number) => void
  onPortChange: (nodeId: string, port: number) => void
}) {
  const [draftPort, setDraftPort] = useState(String(info.port ?? 6980))

  const shortId = info.node_id.split('.')[0]

  return (
    <tr className="border-b border-white/5 hover:bg-white/5 transition-colors">
      <td className="py-3 px-4 text-sm text-oz-text font-mono" title={info.node_id}>
        {shortId}
      </td>
      <td className="py-3 px-4 text-sm text-oz-muted">{info.host}</td>
      <td className="py-3 px-4">
        <input
          type="number"
          min={1024}
          max={65535}
          value={draftPort}
          onChange={(e) => setDraftPort(e.target.value)}
          onBlur={() => {
            const p = parseInt(draftPort, 10)
            if (!isNaN(p) && p > 1023) onPortChange(info.node_id, p)
          }}
          className="w-24 bg-oz-bg border border-white/10 rounded px-2 py-1 text-sm text-oz-text focus:outline-none focus:border-oz-accent"
        />
      </td>
      <td className="py-3 px-4">
        <button
          onClick={() => onToggle(info.node_id, !info.enabled, parseInt(draftPort, 10) || 6980)}
          className={`px-3 py-1 rounded text-xs font-medium transition-colors ${
            info.enabled
              ? 'bg-green-700/60 hover:bg-green-700 text-green-200'
              : 'bg-white/10 hover:bg-white/20 text-oz-muted'
          }`}
        >
          {info.enabled ? 'Enabled' : 'Disabled'}
        </button>
      </td>
    </tr>
  )
}

// ── Routing matrix ─────────────────────────────────────────────────────────

function RoutingMatrix({ links }: { links: AudioLink[] }) {
  const sources = Array.from(new Set(links.map((l) => l.from).filter(Boolean))) as string[]
  const sinks = Array.from(new Set(links.map((l) => l.to).filter(Boolean))) as string[]

  if (sources.length === 0 && sinks.length === 0) {
    return (
      <p className="text-oz-muted text-sm py-4 text-center">
        No active audio links detected.
      </p>
    )
  }

  const isLinked = (src: string, sink: string) =>
    links.some((l) => l.from === src && l.to === sink)

  return (
    <div className="overflow-x-auto">
      <table className="text-xs border-collapse w-full">
        <thead>
          <tr>
            <th className="text-left py-2 px-3 text-oz-muted font-normal w-40">
              Source ↓ / Sink →
            </th>
            {sinks.map((sink) => (
              <th
                key={sink}
                className="py-2 px-3 text-oz-muted font-normal text-center max-w-[120px]"
              >
                <span className="block truncate" title={sink}>
                  {sink}
                </span>
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {sources.map((src) => (
            <tr key={src} className="border-t border-white/5">
              <td className="py-2 px-3 text-oz-text truncate max-w-[160px]" title={src}>
                {src}
              </td>
              {sinks.map((sink) => (
                <td key={sink} className="py-2 px-3 text-center">
                  {isLinked(src, sink) ? (
                    <span
                      className="inline-block w-4 h-4 rounded-full bg-oz-accent"
                      title={`${src} → ${sink}`}
                    />
                  ) : (
                    <span className="inline-block w-4 h-4 rounded-full bg-white/10" />
                  )}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

// ── Main page ──────────────────────────────────────────────────────────────

export default function Audio() {
  const { pwNodes, links, vbanNodes, audioNodes, activeNodeId, loading, error, refresh } = useAudioData()
  const [saving, setSaving] = useState<string | null>(null)
  const [windowsAudioSupported, setWindowsAudioSupported] = useState(false)

  const handleVolumeChange = useCallback(
    async (nodeName: string, volume: number) => {
      setSaving(nodeName)
      try {
        await fetch(`${API}/audio/volume`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ node_name: nodeName, volume }),
        })
        await refresh()
      } finally {
        setSaving(null)
      }
    },
    [refresh]
  )

  const handleMuteToggle = useCallback(async (nodeName: string, mute: boolean) => {
    setSaving(nodeName)
    try {
      await fetch(`${API}/audio/mute`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ node_name: nodeName, mute }),
      })
      await refresh()
    } finally {
      setSaving(null)
    }
  }, [refresh])

  const handleVBANToggle = useCallback(
    async (nodeId: string, enabled: boolean, port: number) => {
      await fetch(`${API}/audio/vban`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ node_id: nodeId, port, enabled }),
      })
      await refresh()
    },
    [refresh]
  )

  const handleVBANPortChange = useCallback(
    async (nodeId: string, port: number) => {
      const node = vbanNodes.find((n) => n.node_id === nodeId)
      if (!node?.enabled) return
      await fetch(`${API}/audio/vban`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ node_id: nodeId, port, enabled: true }),
      })
      await refresh()
    },
    [vbanNodes, refresh]
  )

  const nodeList = Object.values(pwNodes)
  const sinks = nodeList.filter((n) => n.media_class?.toLowerCase().includes('sink'))
  const sources = nodeList.filter((n) => n.media_class?.toLowerCase().includes('source'))
  const others = nodeList.filter(
    (n) =>
      !n.media_class?.toLowerCase().includes('sink') &&
      !n.media_class?.toLowerCase().includes('source')
  )

  return (
    <div className="p-6 space-y-8 max-w-6xl">
      {/* Header */}
      <div className="flex items-center justify-between">
        <div>
          <h1 className="text-2xl font-semibold text-oz-text">Audio Routing</h1>
          <p className="text-oz-muted text-sm mt-1">
            {windowsAudioSupported
              ? 'Windows endpoints, application sessions, and media controls'
              : 'PipeWire nodes, VBAN streams, and routing matrix'}
          </p>
        </div>
        <button
          onClick={refresh}
          className="px-3 py-1.5 rounded-lg bg-white/10 hover:bg-white/20 text-oz-text text-sm transition-colors"
        >
          Refresh
        </button>
      </div>

      {error && !windowsAudioSupported && (
        <div className="bg-red-900/30 border border-red-700/50 rounded-lg px-4 py-3 text-red-300 text-sm">
          {error}
        </div>
      )}

      <WindowsCoreAudioPanel
        nodes={audioNodes}
        activeNodeId={activeNodeId}
        onSupportedChange={setWindowsAudioSupported}
      />

      {loading ? (
        <div className="text-oz-muted text-sm animate-pulse">Loading audio data…</div>
      ) : (
        <>
          {/* ── Volume controls ── */}
          {!windowsAudioSupported && <section>
            <h2 className="text-lg font-medium text-oz-text mb-4">Volume Controls</h2>

            {nodeList.length === 0 ? (
              <p className="text-oz-muted text-sm">
                No PipeWire nodes found. Is PipeWire running on the controller?
              </p>
            ) : (
              <div className="space-y-6">
                {sinks.length > 0 && (
                  <div>
                    <p className="text-xs text-oz-muted uppercase tracking-wider mb-3">
                      Sinks (outputs)
                    </p>
                    <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-3">
                      {sinks.map((n) => (
                        <VolumeCard
                          key={n.id}
                          node={n}
                          onVolumeChange={handleVolumeChange}
                          onMuteToggle={handleMuteToggle}
                        />
                      ))}
                    </div>
                  </div>
                )}

                {sources.length > 0 && (
                  <div>
                    <p className="text-xs text-oz-muted uppercase tracking-wider mb-3">
                      Sources (inputs)
                    </p>
                    <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-3">
                      {sources.map((n) => (
                        <VolumeCard
                          key={n.id}
                          node={n}
                          onVolumeChange={handleVolumeChange}
                          onMuteToggle={handleMuteToggle}
                        />
                      ))}
                    </div>
                  </div>
                )}

                {others.length > 0 && (
                  <div>
                    <p className="text-xs text-oz-muted uppercase tracking-wider mb-3">
                      Other nodes
                    </p>
                    <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-3">
                      {others.map((n) => (
                        <VolumeCard
                          key={n.id}
                          node={n}
                          onVolumeChange={handleVolumeChange}
                          onMuteToggle={handleMuteToggle}
                        />
                      ))}
                    </div>
                  </div>
                )}
              </div>
            )}
          </section>}

          {/* ── VBAN streams ── */}
          <section>
            <h2 className="text-lg font-medium text-oz-text mb-1">VBAN Streams</h2>
            <p className="text-oz-muted text-sm mb-4">
              Enable VBAN audio streaming per node. Set the UDP port and toggle to activate.
            </p>

            {vbanNodes.length === 0 ? (
              <p className="text-oz-muted text-sm">No nodes registered.</p>
            ) : (
              <div className="bg-oz-surface rounded-xl border border-white/5 overflow-hidden">
                <table className="w-full">
                  <thead>
                    <tr className="border-b border-white/10 text-left">
                      <th className="py-3 px-4 text-xs text-oz-muted font-medium uppercase tracking-wider">
                        Node
                      </th>
                      <th className="py-3 px-4 text-xs text-oz-muted font-medium uppercase tracking-wider">
                        Host
                      </th>
                      <th className="py-3 px-4 text-xs text-oz-muted font-medium uppercase tracking-wider">
                        UDP Port
                      </th>
                      <th className="py-3 px-4 text-xs text-oz-muted font-medium uppercase tracking-wider">
                        Status
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {vbanNodes.map((info) => (
                      <VBANRow
                        key={info.node_id}
                        info={info}
                        onToggle={handleVBANToggle}
                        onPortChange={handleVBANPortChange}
                      />
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </section>

          {/* Windows exposes endpoint/session controls, not a realized app-routing graph. */}
          {!windowsAudioSupported && (
            <section>
              <h2 className="text-lg font-medium text-oz-text mb-1">Routing Matrix</h2>
              <p className="text-oz-muted text-sm mb-4">
                Active PipeWire links between sources and sinks. Filled dot = connected.
              </p>
              <div className="bg-oz-surface rounded-xl border border-white/5 p-4">
                <RoutingMatrix links={links} />
              </div>
            </section>
          )}
        </>
      )}

      {saving && (
        <div className="fixed bottom-4 right-4 bg-oz-surface border border-white/10 rounded-lg px-4 py-2 text-sm text-oz-muted shadow-lg">
          Saving…
        </div>
      )}
    </div>
  )
}
