import { useEffect, useMemo, useRef, useState } from 'react'
import { apiFetch } from '../api/client'
import { semanticIntentPreview } from '../intent/localSemanticPreview'
import { classifyTask, type TaskClassification } from '../intent/taskClassifier'
import { planTasks } from '../intent/taskPlan'
import StatusCheck from '../intent/StatusCheck'
import ConditionalCheck from '../intent/ConditionalCheck'
import { videoCondition } from '../intent/conditionalVideo'
import ActivitySettings, { readActivities } from '../intent/ActivitySettings'
import { usePreviewModels } from '../intent/PreviewModels'
import type { GraphPreview, RequestContext } from '../intent/graphPreview'
import PreviewConversation from '../intent/PreviewConversation'
import { ControllerContext } from '../intent/ControllerContext'
import { EndpointSettings } from '../intent/EndpointSettings'
import { readMemory, validMemory, type EndpointHint } from '../intent/endpointMemory'
import { useAuth } from '../auth/AuthContext'
import { emptyHistory, pictureEvent, viewingContext } from '../intent/viewHistory'
declare const __OZMA_GRAPH_PREVIEW__: boolean
import SetupViewer from './SetupViewer'
import { readRecovery, recoveryKey, SetupRecovery } from './SetupRecovery'
import ReceivingPanel from './ReceivingPanel'
import SharingPanel from './SharingPanel'

type GraphDevice = {
  id: string
  name?: string
  type?: string
  ports?: Array<{ direction?: string; media_type?: string }>
}

type StreamIntent = {
  media_type: string
  required?: boolean
}

type RoutingIntent = {
  name: string
  description?: string
  streams?: StreamIntent[]
}

type IntentPreview = {
  condition?: ReturnType<typeof videoCondition>
  plan?: ReturnType<typeof planTasks>
  task?: TaskClassification
  question?: GraphPreview['question']
  delta?: GraphPreview['delta']
  proposals?: GraphPreview['proposals']
  source: 'local-rule-based' | 'local-model'
  intentName: string | null
  summary: string
  signals: string[]
  matchedTarget: GraphDevice | null
}

type IntentPreviewProvider = {
  preview: (
    text: string,
    availableIntents: Record<string, RoutingIntent>,
    devices: GraphDevice[],
  ) => Promise<IntentPreview>
}

type PermissionName = 'view' | 'control' | 'audio' | 'mic' | 'clipboard_read' | 'clipboard_write'

type ApertureReceipt = {
  requested?: { permissions?: string[] }
  effective?: { permissions?: string[] }
  limiting?: Array<{ dimension?: string; frame?: string; provenance?: string }>
  residual?: Array<{ dimension?: string }>
  recourse?: string | null
  policy_version?: string
  input_hash?: string
}

type SessionEnvelope = {
  session?: { id?: string; state?: string; permissions?: string[] }
  offer?: object
  browser_certificate?: string
  setup?: {
    owns_input?: boolean
    previous_owns_input?: boolean
    feedback: { request_id: string; plan_id: string; alternative_id: string; session_id: string; session_state: string }
    residuals?: Array<{ requirement: string; reason: string; recourse: string }>
  }
  aperture?: ApertureReceipt | null
  quality?: {
    requested?: { max_fps?: number; max_bitrate_kbps?: number }
    effective?: { max_fps?: number; max_bitrate_kbps?: number }
    limiting?: Array<{ source?: string; max_fps?: number; max_bitrate_kbps?: number }>
    policy_receipt?: { policy_version?: string; input_hash?: string }
  } | null
}

type SetupPlan = {
  plan: {
    plan_id: string
    request_id: string
    scope: string
    expires_at: string
    required_grants: string[]
    requirements: Array<{ id: string; capability: string }>
    alternatives: Array<{ id: string; route_id: string; target: { resource_id: string } }>
  }
  capture_name: string
  browser: boolean
  expected_input_owner?: string | null
}

type Viewer = { offer: object; certificate: string; control: boolean }

type SavedSetup = {
  id: string
  name: string
  setup_profile?: unknown
}

type SetupProfile = {
  version: 1
  intent: 'control' | 'observe' | 'desktop'
  goal_id?: 'control' | 'observe' | 'desktop' | 'custom' | null
  source_endpoint_id?: string
  target_node_id: string
  permissions: {
    view: true
    control: boolean
    audio: boolean
    microphone: boolean
    clipboard: boolean
  }
  session_options: {
    ttl_seconds: number
    consent: 'always'
    indicate: true
  }
  quality: { max_fps: 15 | 24 | 30; max_bitrate_kbps: 1000 | 2000 | 4000 }
  ui_aperture_level: 'simple' | 'guided' | 'fine' | 'expert'
}

const GOALS = [
  {
    id: 'control',
    title: 'Control another computer',
    description: 'Use this Ozma controller’s keyboard and mouse on a connected computer.',
    intent: 'desktop',
    defaultControl: true,
    defaultAudio: false,
    icon: '⌨',
  },
  {
    id: 'observe',
    title: 'View a computer without controlling it',
    description: 'Watch a connected computer without sending keyboard or mouse input.',
    intent: 'observe',
    defaultControl: false,
    defaultAudio: false,
    icon: '◉',
  },
  {
    id: 'desktop',
    title: 'Use a computer as a full remote workspace',
    description: 'Ask Ozma to find the available picture, sound, and input paths.',
    intent: 'desktop',
    defaultControl: true,
    defaultAudio: true,
    icon: '▣',
  },
  {
    id: 'custom',
    title: 'Create a custom setup',
    description: 'Choose the capabilities and access duration that fit this connection.',
    intent: 'desktop',
    defaultControl: false,
    defaultAudio: false,
    icon: '⚙',
  },
]

const MEDIA_LABELS: Record<string, string> = {
  hid: 'Keyboard and mouse',
  video: 'Picture',
  screen: 'Screen',
  audio: 'Sound',
  control: 'Control connection',
  data: 'Data',
  rgb: 'Lighting',
}

function describeIntentPreview(
  text: string,
  availableIntents: Record<string, RoutingIntent>,
  devices: GraphDevice[],
): IntentPreview {
  const normalized = text.trim().toLowerCase()
  const noInput = /\b(without|no|don't|do not|never)\s+(using\s+)?(any\s+)?(keyboard|mouse|input|control|controlling)|\bwatch[- ]only\b|\bread[- ]only\b/.test(normalized)
  const explicitHidOnly = /\b(keyboard and mouse only|mouse and keyboard only|hid only|without (a )?(screen|video|picture))\b/.test(normalized)
  const previewRequest = /\b(thumbnail|preview|quick glance)\b/.test(normalized)
  const watchRequest = /\b(watch|view|see|monitor|observe|look at)\b/.test(normalized)
  const controlRequest = /\b(control|type|click|keyboard|mouse|interact|kvm)\b/.test(normalized)

  let suggestedIntent: string | null = null
  let summary = ''
  let signals: string[] = []
  if (previewRequest) {
    suggestedIntent = 'preview'
    summary = 'This reads like a request for a low-quality video preview or thumbnail.'
    signals = ['preview or thumbnail wording']
  } else if (explicitHidOnly) {
    suggestedIntent = 'control'
    summary = 'This reads like keyboard and mouse input without a picture stream.'
    signals = ['keyboard/mouse-only wording']
  } else if (noInput || (watchRequest && !controlRequest)) {
    suggestedIntent = 'observe'
    summary = 'This reads like watching the target without sending keyboard or mouse input.'
    signals = noInput ? ['watch-only or no-input wording'] : ['watch or view wording']
  } else if (controlRequest) {
    suggestedIntent = 'desktop'
    summary = 'This reads like an interactive desktop session with a picture and keyboard/mouse input.'
    signals = ['interactive control wording']
  } else if (watchRequest) {
    suggestedIntent = 'observe'
    summary = 'This reads like a request to view or monitor the target.'
    signals = ['watch or view wording']
  }

  if (!suggestedIntent || !availableIntents[suggestedIntent]) {
    return {
      source: 'local-rule-based',
      intentName: null,
      summary: 'I cannot map that wording to a built-in routing intent yet. Try describing whether you want to watch, interact with, or preview a computer.',
      signals: [],
      matchedTarget: null,
    }
  }

  const matchedTarget = devices.filter(device => {
    const name = device.name?.normalize('NFKC').trim().toLowerCase()
    if (!name || name.length < 2) return false
    const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
    return new RegExp(`(^|[^\\p{L}\\p{N}_])${escaped}($|[^\\p{L}\\p{N}_])`, 'u').test(text.normalize('NFKC').toLowerCase())
  })
  const uniqueTarget = matchedTarget.length === 1 ? matchedTarget[0] : null
  return {
    source: 'local-rule-based',
    intentName: suggestedIntent,
    summary,
    signals,
    matchedTarget: uniqueTarget,
  }
}

// Narrow seam keeps inference and fallback independent of UI/routing state.
const intentPreviewProvider: IntentPreviewProvider = {
  async preview(text, availableIntents, devices) {
    try {
      return await semanticIntentPreview(text, availableIntents, devices)
    } catch {
      return describeIntentPreview(text, availableIntents, devices)
    }
  },
}

function streamPreview(intent: RoutingIntent): string {
  const streams = intent.streams ?? []
  if (streams.length === 0) return 'The routing intent does not list any streams.'
  return streams.map(stream => {
    const label = MEDIA_LABELS[stream.media_type] ?? stream.media_type
    return `${label} ${stream.required === false ? 'optional' : 'required'}`
  }).join('; ')
}

function displayName(device: GraphDevice): string {
  const name = device.name?.trim()
  if (name) return name
  if (device.type === 'controller') return 'This Ozma controller'
  if (device.type === 'node') return 'Connected computer'
  if (device.type === 'target') return 'Computer connected to an Ozma node'
  return device.type ? `${device.type} device` : 'Ozma device'
}

function responseError(data: unknown, fallback: string): string {
  if (data && typeof data === 'object') {
    const value = data as { detail?: unknown; error?: unknown; message?: unknown; details?: { residuals?: Array<{ reason: string; recourse: string }> } }
    const residuals = value.details?.residuals
    if (residuals?.length) return residuals.map(item => `${item.reason} ${item.recourse}`).join(' ')
    for (const candidate of [value.detail, value.error, value.message]) {
      if (typeof candidate === 'string' && candidate.trim()) return candidate
    }
  }
  return fallback
}

const PERMISSION_LABELS: Record<PermissionName, string> = {
  view: 'View the computer',
  control: 'Keyboard and mouse',
  audio: 'Listen to audio',
  mic: 'Send microphone audio',
  clipboard_read: 'Read clipboard',
  clipboard_write: 'Write clipboard',
}

function sessionEnvelope(data: unknown): SessionEnvelope {
  if (!data || typeof data !== 'object') return {}
  const value = data as SessionEnvelope
  return value.session ? value : { session: data as SessionEnvelope['session'] }
}

function matchesSession(data: SessionEnvelope, id: string): boolean {
  const state = data.session?.state
  const feedback = data.setup?.feedback
  return data.session?.id === id && typeof state === 'string' && state.length > 0 &&
    (!feedback || (feedback.session_id === id && feedback.session_state === state))
}

function terminalSession(data: SessionEnvelope, id: string): boolean {
  return matchesSession(data, id) && ['ended', 'rejected', 'timed_out', 'failed'].includes(data.session?.state?.toLowerCase() ?? '')
}

function checkedSession(data: unknown, id: string): SessionEnvelope {
  const result = sessionEnvelope(data)
  if (!matchesSession(result, id)) throw new Error('The target did not confirm the state of this request. Check the original computer.')
  return result
}

function permissionNames(value: unknown): string[] | null {
  if (!value || typeof value !== 'object') return null
  const permissions = (value as { permissions?: unknown }).permissions
  return Array.isArray(permissions) && permissions.every(item => typeof item === 'string')
    ? permissions
    : null
}

function friendlyState(state: string): string {
  return state.split('_').map(part => part ? part[0].toUpperCase() + part.slice(1) : part).join(' ')
}

function decodeSetupProfile(value: unknown): SetupProfile {
  const unsupported = () => new Error('This saved setup is incomplete or uses an unsupported format. Create a new setup and save it again.')
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw unsupported()
  const profile = value as Record<string, unknown>
  if (!Object.keys(profile).every(key => [
    'version', 'intent', 'goal_id', 'source_endpoint_id', 'target_node_id', 'permissions', 'session_options', 'quality', 'ui_aperture_level',
  ].includes(key))) throw unsupported()
  if (profile.version !== 1) throw unsupported()
  if (!['control', 'observe', 'desktop'].includes(String(profile.intent))) throw unsupported()
  if (profile.goal_id !== undefined && profile.goal_id !== null && !['control', 'observe', 'desktop', 'custom'].includes(String(profile.goal_id))) throw unsupported()
  if (typeof profile.target_node_id !== 'string' || !profile.target_node_id.trim() ||
      profile.target_node_id !== profile.target_node_id.trim() || profile.target_node_id.length > 255) throw unsupported()
  if (profile.source_endpoint_id !== undefined &&
      (typeof profile.source_endpoint_id !== 'string' || !profile.source_endpoint_id.trim() ||
       profile.source_endpoint_id !== profile.source_endpoint_id.trim() || profile.source_endpoint_id.length > 255)) throw unsupported()
  if (!['simple', 'guided', 'fine', 'expert'].includes(String(profile.ui_aperture_level))) throw unsupported()

  const quality = profile.quality === undefined ? {} : profile.quality
  if (!quality || typeof quality !== 'object' || Array.isArray(quality)) throw unsupported()
  const qualityValues = quality as Record<string, unknown>
  const maxFps = qualityValues.max_fps === undefined ? 30 : qualityValues.max_fps
  const maxBitrateKbps = qualityValues.max_bitrate_kbps === undefined ? 2000 : qualityValues.max_bitrate_kbps
  if (!Object.keys(qualityValues).every(key => ['max_fps', 'max_bitrate_kbps'].includes(key)) ||
      typeof maxFps !== 'number' || ![15, 24, 30].includes(maxFps) ||
      typeof maxBitrateKbps !== 'number' || ![1000, 2000, 4000].includes(maxBitrateKbps)) throw unsupported()
  const migratedQuality = { max_fps: maxFps as 15 | 24 | 30, max_bitrate_kbps: maxBitrateKbps as 1000 | 2000 | 4000 }

  const permissions = profile.permissions
  if (!permissions || typeof permissions !== 'object' || Array.isArray(permissions)) throw unsupported()
  const permissionValues = permissions as Record<string, unknown>
  if (!Object.keys(permissionValues).every(key => ['view', 'control', 'audio', 'microphone', 'clipboard'].includes(key)) ||
      permissionValues.view !== true ||
      !['control', 'audio', 'microphone', 'clipboard'].every(key => typeof permissionValues[key] === 'boolean') ||
      (permissionValues.microphone === true && permissionValues.audio !== true)) throw unsupported()

  const options = profile.session_options
  if (!options || typeof options !== 'object' || Array.isArray(options)) throw unsupported()
  const sessionOptions = options as Record<string, unknown>
  if (!Object.keys(sessionOptions).every(key => ['ttl_seconds', 'consent', 'indicate'].includes(key)) ||
      typeof sessionOptions.ttl_seconds !== 'number' || !Number.isInteger(sessionOptions.ttl_seconds) ||
      sessionOptions.ttl_seconds < 1 || sessionOptions.ttl_seconds > 86400 ||
      sessionOptions.consent !== 'always' || sessionOptions.indicate !== true) throw unsupported()

  return { ...profile, quality: migratedQuality } as SetupProfile
}

export default function SetupPage() {
  const { user } = useAuth()
  const userId = user?.auth_enabled === true && user.id ? user.id : ''
  return <SetupWorkspace key={userId} userId={userId} />
}

function SetupWorkspace({ userId }: { userId: string }) {
  const [activities, setActivities] = useState(() => __OZMA_GRAPH_PREVIEW__ && import.meta.env.PROD ? readActivities(userId) : [])
  const [hints, setHints] = useState<EndpointHint[]>([])
  const [devices, setDevices] = useState<GraphDevice[]>([])
  const [intents, setIntents] = useState<Record<string, RoutingIntent>>({})
  const [intentText, setIntentText] = useState('')
  const [intentPreview, setIntentPreview] = useState<IntentPreview | null>(null)
  const [intentPreviewPending, setIntentPreviewPending] = useState(false)
  const { model: compact, controls: modelControls, fallback } = usePreviewModels()
  useEffect(() => {
    if (__OZMA_GRAPH_PREVIEW__ && import.meta.env.PROD) {
      void import('../intent/graphPreview').then(m => m.prepareGraphPreview()).catch(() => undefined)
    }
  }, [])
  const [selectedGoal, setSelectedGoal] = useState('control')
  const [showInboundInstructions, setShowInboundInstructions] = useState(false)
  const [source, setSource] = useState('controller')
  const [destination, setDestination] = useState('')
  const [detailLevel, setDetailLevel] = useState<'simple' | 'guided' | 'fine' | 'expert'>('simple')
  const [control, setControl] = useState(true)
  const [audio, setAudio] = useState(false)
  const [microphone, setMicrophone] = useState(false)
  const [clipboard, setClipboard] = useState(false)
  const [sessionLength, setSessionLength] = useState(3600)
  const [maxFps, setMaxFps] = useState<15 | 24 | 30>(30)
  const [maxBitrateKbps, setMaxBitrateKbps] = useState<1000 | 2000 | 4000>(2000)
  const [savedSetups, setSavedSetups] = useState<SavedSetup[]>([])
  const [savedSetupId, setSavedSetupId] = useState('')
  const [setupName, setSetupName] = useState('My setup')
  const [profileMessage, setProfileMessage] = useState<string | null>(null)
  const [savingProfile, setSavingProfile] = useState(false)
  const [session, setSession] = useState<SessionEnvelope | null>(null)
  const [sessionTarget, setSessionTarget] = useState('')
  const [sessionBrowser, setSessionBrowser] = useState(false)
  const [originId, setOriginId] = useState('')
  const [chosenVideoId, setChosenVideoId] = useState('')
  const [prior, setPrior] = useState<RequestContext['prior']>()
  const [history, setHistory] = useState(emptyHistory)
  const [reviewed, setReviewed] = useState<{ key: string; candidate: SetupPlan } | null>(null)
  const [viewer, setViewer] = useState<Viewer | null>(null)
  const [previous, setPrevious] = useState<{ session: SessionEnvelope; viewer: Viewer; id: string } | null>(null)
  const { pictureId, previousId } = viewingContext(history, viewer && !['ended', 'rejected', 'timed_out', 'failed'].includes(session?.session?.state?.toLowerCase() ?? '') ? session?.session?.id : undefined, !!previous)
  const [replacementPicture, setReplacementPicture] = useState(false)
  const [refreshingSession, setRefreshingSession] = useState(false)
  const [startingSession, setStartingSession] = useState(false)
  const [stoppingSession, setStoppingSession] = useState(false)
  const [sessionMessage, setSessionMessage] = useState<string | null>(null)
  const [loading, setLoading] = useState(true)
  const [checking, setChecking] = useState(false)
  const [requesting, setRequesting] = useState(false)
  const [requestTarget, setRequestTarget] = useState('')
  const accepting = useRef(false)
  const [recovery, setRecovery] = useState(readRecovery)
  const [expiredAt, setExpiredAt] = useState<number>()
  const [focusResult, setFocusResult] = useState('')
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    let cancelled = false
    async function load() {
      setLoading(true)
      setError(null)
      try {
        const [deviceResponse, intentResponse, scenarioResponse] = await Promise.all([
          apiFetch('/api/v1/graph/devices'),
          apiFetch('/api/v1/routing/intents'),
          apiFetch('/api/v1/scenarios'),
        ])
        const deviceData = await deviceResponse.json().catch(() => ({}))
        const intentData = await intentResponse.json().catch(() => ({}))
        const scenarioData = await scenarioResponse.json().catch(() => ({}))
        if (!deviceResponse.ok) throw new Error(responseError(deviceData, `Could not load Ozma devices (${deviceResponse.status}).`))
        if (!intentResponse.ok) throw new Error(responseError(intentData, `Could not load setup options (${intentResponse.status}).`))
        if (!scenarioResponse.ok) throw new Error(responseError(scenarioData, `Could not load saved setups (${scenarioResponse.status}).`))
        if (cancelled) return
        const loadedDevices: GraphDevice[] = Array.isArray(deviceData.devices) ? deviceData.devices : []
        setDevices(loadedDevices)
        if (__OZMA_GRAPH_PREVIEW__ && import.meta.env.PROD && userId) {
          try {
            const memory = validMemory(readMemory(userId, localStorage), loadedDevices)
            setHints(memory.hints)
            setOriginId(memory.originId)
          } catch { /* Storage is optional. Never restore from a different account. */ }
        }
        setIntents(intentData.intents && typeof intentData.intents === 'object' ? intentData.intents : {})
        const loadedSetups: SavedSetup[] = Array.isArray(scenarioData.scenarios) ? scenarioData.scenarios : []
        setSavedSetups(loadedSetups)

        const targets = loadedDevices.filter(device => device.type === 'node')
        if (targets.length > 0) setDestination(targets[0].id)

        const lastSetupId = localStorage.getItem('ozma_last_setup_profile')
        if (lastSetupId) {
          if (loadedSetups.some(item => item.id === lastSetupId && item.setup_profile)) {
            await loadSetup(lastSetupId)
          } else {
            localStorage.removeItem('ozma_last_setup_profile')
          }
        }
      } catch (loadError) {
        if (!cancelled) setError(loadError instanceof Error ? loadError.message : 'Could not load setup options.')
      } finally {
        if (!cancelled) setLoading(false)
      }
    }
    void load()
    return () => { cancelled = true }
  }, [])

  useEffect(() => {
    const text = intentText.trim()
    if (!text) {
      setIntentPreview(null)
      setIntentPreviewPending(false)
      return
    }
    if (loading) {
      setIntentPreviewPending(true)
      return
    }

    let cancelled = false
    setIntentPreviewPending(true)
    const timer = window.setTimeout(() => {
      async function preview(): Promise<IntentPreview> {
        // Avoid loading a second inference session alongside the optional pack.
        const task = await classifyTask(text, !compact)
        const plan = planTasks(task, devices)
        if (__OZMA_GRAPH_PREVIEW__ && import.meta.env.PROD) {
          const condition = videoCondition(text, devices, { originId, pictureId, hints }, activities)
          if (condition) return { condition, source: 'local-rule-based', signals: [], matchedTarget: null, intentName: null,
            summary: 'One-time condition check. Nothing has been scheduled.' }
        }
        const classification: IntentPreview = {
          task, plan, source: task.parts.some(p => p.method === 'MiniLM') ? 'local-model' : 'local-rule-based',
          summary: plan.length && plan.every(s => s.result) ? 'Answered locally. No route is suggested.' : task.summary,
          signals: [], intentName: null, matchedTarget: null,
        }
        if (cancelled || task.reviewOnly) return classification
        if (!Object.keys(intents).length) return { ...classification, summary: 'The routing intent catalog is unavailable. No route is suggested.' }
        if (__OZMA_GRAPH_PREVIEW__ && import.meta.env.PROD) {
          const { graphPreview } = await import('../intent/graphPreview')
          const result = await graphPreview(text, intents, devices, compact, { originId, pictureId, previousId, prior, chosenVideoId, hints })
          if (result) return { ...result, task }
        }
        if (task.structure !== 'Single task' || task.parts[0]?.kind !== 'routing') return classification
        const result = await (compact ?? intentPreviewProvider).preview(text, intents, devices)
        return { ...result, task }
      }
      void preview()
        .then(preview => {
          if (!cancelled) setIntentPreview(preview)
        })
        .catch(() => {
          if (!cancelled) {
            setIntentPreview(null)
            if (compact) fallback()
          }
        })
        .finally(() => {
          if (!cancelled) setIntentPreviewPending(false)
        })
    }, 300)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [intentText, intents, devices, loading, compact, originId, pictureId, previousId, prior, chosenVideoId, hints, activities])

  function changeOrigin(id: string) {
    setOriginId(id)
    setChosenVideoId('')
    setPrior(undefined)
    setHistory(h => ({ ...h, recent: [] }))
  }

  const goal = GOALS.find(item => item.id === selectedGoal) ?? GOALS[0]
  const routingIntent = goal.id === 'custom'
    ? (control ? 'desktop' : 'observe')
    : goal.intent
  const intent = intents[routingIntent]
  const endpointOptions = useMemo(
    () => devices.filter(device => device.type === 'controller' || device.type === 'node' || device.type === 'target'),
    [devices],
  )
  const routeCheckSource = endpointOptions.find(device => device.id === source)
  const routeCheckSourceLabel = routeCheckSource
    ? displayName(routeCheckSource)
    : source === 'controller'
      ? 'this Ozma controller'
      : 'a saved starting computer that is no longer available'
  const targetDevice = endpointOptions.find(device => device.id === destination)
  const targetNodeId = targetDevice?.type === 'node' && destination.startsWith('node:')
    ? destination.slice('node:'.length)
    : ''
  const choices = {
    source, control, audio, microphone: audio && microphone, clipboard,
    quality: { max_fps: maxFps, max_bitrate_kbps: maxBitrateKbps }, ttl_seconds: sessionLength,
  }
  const planChoices = JSON.stringify(choices)
  const planKey = `${targetNodeId}:${planChoices}`
  const candidate = reviewed?.key === planKey ? reviewed.candidate : null
  const expires = recovery?.expires ?? (reviewed ? Date.parse(reviewed.candidate.plan.expires_at) : undefined)
  const expired = expires !== undefined && (expires === expiredAt || !(expires > Date.now()))
  useEffect(() => {
    if (expires === undefined || !Number.isFinite(expires)) return
    const deadline = expires
    let timer: number
    function update() {
      const left = deadline - Date.now()
      window.clearTimeout(timer)
      if (left > 0) timer = window.setTimeout(update, Math.min(left, 120000))
      else {
        const focused = document.activeElement?.id
        if (focused === 'setup-retry') setFocusResult('setup-recovery')
        if (focused === 'setup-accept') setFocusResult('setup-expired')
        setExpiredAt(deadline)
      }
    }
    update()
    document.addEventListener('visibilitychange', update)
    return () => {
      window.clearTimeout(timer)
      document.removeEventListener('visibilitychange', update)
    }
  }, [expires])
  const requestedPermissions: PermissionName[] = [
    'view',
    ...(control ? ['control' as const] : []),
    ...(audio ? ['audio' as const] : []),
    ...(audio && microphone ? ['mic' as const] : []),
    ...(clipboard ? ['clipboard_read' as const, 'clipboard_write' as const] : []),
  ]
  const effectivePermissions = session?.aperture
    ? permissionNames(session.aperture.effective)
    : null
  const grantedPermissions = Array.isArray(session?.session?.permissions)
    ? session.session.permissions
    : null

  const sessionState = session?.session?.state?.toLowerCase() ?? ''
  const sessionTerminal = !!session?.session?.id && terminalSession(session, session.session.id)
  const sessionOpen = Boolean(session?.session?.id) && !sessionTerminal
  const canStartApprovedSession = sessionState === 'preparing' || (sessionState === 'ready' && !viewer)
  const sessionId = session?.session?.id
  const sessionOwnsInput = session?.setup?.owns_input === true
  const canPrepareReplacement = Boolean(sessionId && sessionOpen && sessionOwnsInput && viewer && !previous && sessionTarget === targetNodeId)
  const canAccept = Boolean(candidate && !previous && (candidate.expected_input_owner
    ? canPrepareReplacement && candidate.expected_input_owner === sessionId : !sessionOpen))

  // Disabled or removed buttons drop keyboard focus. Announce the result on a
  // non-actionable element; don't interrupt someone who tabbed elsewhere.
  useEffect(() => {
    if (!focusResult) return
    setFocusResult('')
    if (document.activeElement !== document.body && !document.activeElement?.matches(':disabled')) return
    const element = document.getElementById(focusResult)
    element?.focus({ preventScroll: true })
    // A long warning can exceed the pane. Keep the original target at its top.
    const pane = element?.closest('main')
    if (element && pane) {
      const inset = focusResult === 'machines-heading' ? 8 : Math.max(8, (pane.clientHeight - element.offsetHeight) / 2)
      pane.scrollBy({ top: element.getBoundingClientRect().top - pane.getBoundingClientRect().top - inset })
    }
  }, [focusResult])

  // The open session lives only in this page. Keep its warning across reloads
  // until a matching terminal receipt, including a rejection on refresh.
  useEffect(() => {
    if (!sessionTerminal || requesting || recovery || previous) return
    try {
      sessionStorage.removeItem(recoveryKey)
    } catch {
      setError('Could not clear the request warning. Check browser storage settings.')
    }
  }, [sessionTerminal, requesting, recovery, previous])

  useEffect(() => {
    if (!sessionTarget || !sessionId || !viewer?.control || !sessionOpen) return
    const abort = new AbortController()
    const url = `/api/v1/nodes/${encodeURIComponent(sessionTarget)}/sessions/${encodeURIComponent(sessionId)}`
    let pending = false
    const poll = async () => {
      if (pending) return
      pending = true
      try {
        const response = await apiFetch(url, { signal: abort.signal })
        const data = response.ok ? sessionEnvelope(await response.json()) : null
        recordFocus(data)
      } catch {
        recordFocus(null)
      } finally {
        pending = false
      }
    }
    function recordFocus(data: SessionEnvelope | null) {
      if (abort.signal.aborted) return
      setSession(current => {
        if (!current || current.session?.id !== sessionId) return current
        if (data && sessionId && matchesSession(data, sessionId)) return data
        return current.setup ? { ...current, setup: { ...current.setup, owns_input: false, previous_owns_input: false } } : current
      })
    }
    void poll()
    const interval = window.setInterval(() => void poll(), 1000)
    return () => { abort.abort(); window.clearInterval(interval) }
  }, [sessionTarget, sessionId, viewer, sessionOpen])

  function chooseGoal(goalId: string) {
    const nextGoal = GOALS.find(item => item.id === goalId)
    setSelectedGoal(goalId)
    setControl(nextGoal?.defaultControl ?? false)
    setAudio(nextGoal?.defaultAudio ?? false)
    setMicrophone(false)
    setClipboard(false)
    setError(null)
  }

  function resetToRecommended() {
    setControl(goal.defaultControl)
    setAudio(goal.defaultAudio)
    setMicrophone(false)
    setClipboard(false)
    setSessionLength(3600)
    setMaxFps(30)
    setMaxBitrateKbps(2000)
    setSessionMessage(null)
    setError(null)
    setProfileMessage('Recommended choices restored. Save the setup if you want to keep them.')
  }

  async function checkSetup() {
    if (recovery || accepting.current || sessionOpen || previous) return
    if (!source || !destination) {
      setError('Choose the Ozma devices this setup should connect.')
      return
    }
    if (!targetNodeId) {
      setError('Choose a connected node for the native session plan.')
      return
    }
    setChecking(true)
    setReviewed(null)
    setError(null)
    try {
      const response = await apiFetch(`/api/v1/nodes/${encodeURIComponent(targetNodeId)}/setup-plans`, {
        method: 'POST', headers: { 'Content-Type': 'application/json' }, body: planChoices,
      })
      const data = await response.json().catch(() => ({})) as SetupPlan
      if (!response.ok) throw new Error(responseError(data, `Ozma could not check this setup (${response.status}).`))
      setReviewed({ key: planKey, candidate: data })
      setFocusResult('setup-preview')
    } catch (checkError) {
      setError(checkError instanceof Error ? checkError.message : 'Ozma could not check this setup.')
      setFocusResult('setup-error')
    } finally {
      setChecking(false)
    }
  }

  async function checkReplacement() {
    if (recovery || accepting.current || !canPrepareReplacement || !sessionId) return
    setChecking(true)
    setReviewed(null)
    setError(null)
    try {
      const response = await apiFetch(`/api/v1/nodes/${encodeURIComponent(sessionTarget)}/setup-plans`, {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ ...choices, expected_input_owner: sessionId, source: 'controller',
          control: true, audio: false, microphone: false, clipboard: false }),
      })
      const data = await response.json().catch(() => ({})) as SetupPlan
      if (!response.ok) throw new Error(responseError(data, 'Could not prepare a replacement plan.'))
      if (!data.browser || data.expected_input_owner !== sessionId) throw new Error('The target did not return a matching browser replacement plan.')
      setReviewed({ key: `${sessionTarget}:${planChoices}`, candidate: data })
    } catch (error) {
      setError(error instanceof Error ? error.message : 'Could not prepare a replacement plan.')
    } finally {
      setChecking(false)
    }
  }

  async function saveSetup() {
    if (!targetNodeId) {
      setError('Choose a connected computer before saving this setup.')
      return
    }
    setSavingProfile(true)
    setError(null)
    setProfileMessage(null)
    const profile = {
      version: 1,
      intent: routingIntent,
      goal_id: goal.id,
      source_endpoint_id: source,
      target_node_id: targetNodeId,
      permissions: { view: true, control, audio, microphone: audio && microphone, clipboard },
      session_options: { ttl_seconds: sessionLength, consent: 'always', indicate: true },
      quality: { max_fps: maxFps, max_bitrate_kbps: maxBitrateKbps },
      ui_aperture_level: detailLevel,
    }
    const id = savedSetupId || `setup-${crypto.randomUUID()}`
    try {
      const response = await apiFetch(savedSetupId
        ? `/api/v1/scenarios/${encodeURIComponent(id)}/setup-profile`
        : `/api/v1/scenarios?scenario_id=${encodeURIComponent(id)}`, {
        method: savedSetupId ? 'PATCH' : 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(savedSetupId
          ? { name: setupName, setup_profile: profile }
          : { name: setupName, node_id: targetNodeId, setup_profile: profile }),
      })
      const data = await response.json().catch(() => ({}))
      if (!response.ok) throw new Error(responseError(data, `Could not save this setup (${response.status}).`))
      const saved = data as SavedSetup
      const savedId = saved.id || id
      setSavedSetupId(savedId)
      localStorage.setItem('ozma_last_setup_profile', savedId)
      const refreshed = await apiFetch('/api/v1/scenarios')
      const refreshedData = await refreshed.json().catch(() => ({}))
      if (refreshed.ok && Array.isArray(refreshedData.scenarios)) setSavedSetups(refreshedData.scenarios)
      setProfileMessage('Setup saved. Saving a profile does not request access or start a session.')
    } catch (saveError) {
      setError(saveError instanceof Error ? saveError.message : 'Could not save this setup.')
    } finally {
      setSavingProfile(false)
    }
  }

  async function loadSetup(id: string) {
    setSavedSetupId(id)
    setProfileMessage(null)
    if (!id) {
      localStorage.removeItem('ozma_last_setup_profile')
      return
    }
    setError(null)
    try {
      const response = await apiFetch(`/api/v1/scenarios/${encodeURIComponent(id)}`)
      const data = await response.json().catch(() => ({}))
      if (!response.ok) throw new Error(responseError(data, `Could not load this setup (${response.status}).`))
      const saved = data as SavedSetup
      const profile = decodeSetupProfile(saved.setup_profile)
      const permissions = profile.permissions
      setSetupName(saved.name || 'My setup')
      setSelectedGoal(profile.goal_id ?? (profile.intent === 'control' ? 'control' : profile.intent))
      setSource(typeof profile.source_endpoint_id === 'string' ? profile.source_endpoint_id : 'controller')
      setDestination(`node:${profile.target_node_id}`)
      setControl(permissions.control)
      setAudio(permissions.audio)
      setMicrophone(permissions.microphone)
      setClipboard(permissions.clipboard)
      setSessionLength(profile.session_options.ttl_seconds)
      setMaxFps(profile.quality.max_fps)
      setMaxBitrateKbps(profile.quality.max_bitrate_kbps)
      setDetailLevel(profile.ui_aperture_level)
      localStorage.setItem('ozma_last_setup_profile', id)
      setProfileMessage('Setup loaded. Review it and request access separately if you want a session.')
    } catch (loadError) {
      localStorage.removeItem('ozma_last_setup_profile')
      setError(loadError instanceof Error ? loadError.message : 'Could not load this setup.')
    }
  }

  function resolveRecovery() {
    if (!recovery || accepting.current || !(Date.now() >= recovery.expires)) return
    try {
      if (!sessionOpen) sessionStorage.removeItem(recoveryKey)
      setRecovery(null)
      setReviewed(null)
      setFocusResult('machines-heading')
    } catch {
      setError('Could not clear the request warning. Check browser storage settings.')
    }
  }

  async function requestAccess(retry = false) {
    if (accepting.current || checking || requesting) return
    if (retry ? !recovery?.retry : recovery !== null) return
    if (!targetNodeId || !candidate || !canAccept) {
      setError('Check and review the native route before requesting access.')
      return
    }
    const deadline = Date.parse(candidate.plan.expires_at)
    if (expired || !(deadline > Date.now())) {
      setExpiredAt(deadline)
      setFocusResult(recovery ? 'setup-recovery' : 'setup-expired')
      return
    }
    const warning = { target: targetNodeId, expires: deadline }
    try {
      sessionStorage.setItem(recoveryKey, JSON.stringify(warning))
    } catch {
      setError('Could not save a recovery warning in this tab. Check browser storage settings. No request was sent.')
      return
    }
    accepting.current = true
    setRequestTarget(targetNodeId)
    setRequesting(true)
    setError(null)
    setSessionMessage(null)
    let retryable = true
    let reason: string | undefined
    try {
      const response = await apiFetch(`/api/v1/nodes/${encodeURIComponent(targetNodeId)}/setup-plans/${encodeURIComponent(candidate.plan.plan_id)}/accept`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ alternative_id: candidate.plan.alternatives[0].id }),
      })
      const data = await response.json().catch(() => ({}))
      if (!response.ok) {
        const residual = data?.details?.residuals?.[0]
        retryable = (response.status >= 500 || response.status === 408) && (!residual || residual.requirement === 'target')
        const message = residual?.reason ?? data?.error ?? data?.detail
        reason = typeof message === 'string' ? message : `The controller returned status ${response.status}.`
        // The controller also forwards specific node refusals under "plan".
        // Only replace its generic plan lookup miss, which implies prior approval.
        if (response.status === 409 && residual?.requirement === 'plan' &&
            reason.startsWith('This plan is unavailable, expired or does not match the approved request.')) {
          reason = 'This plan is unavailable. The controller may have restarted or a different process may have handled this request. The plan could also have expired or changed. This response does not confirm approval or rule out an earlier request.'
        }
        throw new Error(reason)
      }
      const envelope = sessionEnvelope(data)
      const feedback = envelope.setup?.feedback
      if (!envelope.session?.id || typeof envelope.session.id !== 'string' || !envelope.session.state ||
          typeof envelope.session.state !== 'string' || !feedback || !candidate.plan.request_id ||
          feedback.request_id !== candidate.plan.request_id || feedback.plan_id !== candidate.plan.plan_id ||
          feedback.alternative_id !== candidate.plan.alternatives[0].id || feedback.session_id !== envelope.session.id ||
          feedback.session_state !== envelope.session.state) throw new Error('Unconfirmed Setup response')
      retryable = false
      const reportedFps = envelope.quality?.requested?.max_fps
      const effectiveFps = envelope.quality?.effective?.max_fps
      const reportedBitrate = envelope.quality?.requested?.max_bitrate_kbps
      const effectiveBitrate = envelope.quality?.effective?.max_bitrate_kbps
      if (reportedFps !== maxFps || !Number.isInteger(effectiveFps) || !effectiveFps || effectiveFps > maxFps ||
          reportedBitrate !== maxBitrateKbps || !Number.isInteger(effectiveBitrate) || !effectiveBitrate || effectiveBitrate > maxBitrateKbps) {
        let requestEnded = false
        if (envelope.session?.id) {
          try {
            const endResponse = await apiFetch(`/api/v1/nodes/${encodeURIComponent(targetNodeId)}/sessions/${encodeURIComponent(envelope.session.id)}/stop`, {
              method: 'POST',
              headers: { 'Content-Type': 'application/json' },
              body: JSON.stringify({}),
            })
            requestEnded = endResponse.ok && terminalSession(sessionEnvelope(await endResponse.json()), envelope.session.id)
          } catch {
            requestEnded = false
          }
        }
        if (!requestEnded) {
          reason = 'The target did not confirm the video-quality settings or that the request ended. Update the target before trying again.'
          throw new Error(reason)
        }
        if (!sessionOpen) sessionStorage.removeItem(recoveryKey)
        setRecovery(null)
        setReviewed(null)
        setError('The target computer did not confirm the requested video-quality settings. Ozma ended this request; update the target node before requesting access again.')
        return
      }
      setRecovery(null)
      setReviewed(null)
      if (candidate.expected_input_owner && session && viewer && sessionId) {
        setPrevious({ session, viewer, id: sessionId })
        setViewer(null)
        setReplacementPicture(false)
      }
      setSession(envelope)
      setSessionTarget(targetNodeId)
      setSessionBrowser(candidate.browser)
      setFocusResult('setup-request-state')
    } catch {
      setRecovery({ ...warning, reason, retry: retryable && !retry })
      setFocusResult('setup-recovery')
    } finally {
      accepting.current = false
      setRequesting(false)
    }
  }

  async function refreshSession() {
    const id = session?.session?.id
    if (!sessionTarget || !id) return
    setRefreshingSession(true)
    setError(null)
    setSessionMessage(null)
    try {
      const response = await apiFetch(`/api/v1/nodes/${encodeURIComponent(sessionTarget)}/sessions/${encodeURIComponent(id)}`)
      const data = await response.json().catch(() => ({}))
      if (!response.ok) throw new Error(responseError(data, `Could not refresh this request (${response.status}).`))
      setSession(checkedSession(data, id))
      setSessionMessage('Latest session state received from the target computer.')
    } catch (refreshError) {
      setError(refreshError instanceof Error ? refreshError.message : 'Could not refresh the session request.')
    } finally {
      setRefreshingSession(false)
    }
  }

  async function startSession() {
    const id = session?.session?.id
    if (!sessionTarget || !id) return
    setStartingSession(true)
    setError(null)
    setSessionMessage(null)
    try {
      const response = await apiFetch(`/api/v1/nodes/${encodeURIComponent(sessionTarget)}/sessions/${encodeURIComponent(id)}/start`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({}),
      })
      const data = await response.json().catch(() => ({}))
      if (!response.ok) {
        const current = await apiFetch(`/api/v1/nodes/${encodeURIComponent(sessionTarget)}/sessions/${encodeURIComponent(id)}`)
        if (current.ok) setSession(checkedSession(await current.json(), id))
        throw new Error(responseError(data, `Could not start this session (${response.status}).`))
      }
      const updated = checkedSession(data, id)
      setSession(updated)
      const state = updated.session?.state
      if (updated.offer && updated.browser_certificate) {
        setViewer({ offer: updated.offer, certificate: updated.browser_certificate, control: updated.session?.permissions?.includes('control') === true })
      } else if (sessionBrowser) {
        void stopSession('The target did not return the approved browser offer and certificate.')
      }
      setSessionMessage(state
        ? `The target approved the request. Session state: ${friendlyState(state)}. Media and input connection are not confirmed by this status.`
        : 'The target approved the request. Media and input connection are not confirmed by this response.')
    } catch (startError) {
      setError(startError instanceof Error ? startError.message : 'Could not start the session.')
    } finally {
      setStartingSession(false)
    }
  }

  async function stopSession(failure?: string) {
    const id = session?.session?.id
    if (!sessionTarget || !id) return
    setStoppingSession(true)
    setError(null)
    setSessionMessage(null)
    try {
      let response = await apiFetch(`/api/v1/nodes/${encodeURIComponent(sessionTarget)}/sessions/${encodeURIComponent(id)}/stop`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({}),
      })
      if (response.status === 409) {
        response = await apiFetch(`/api/v1/nodes/${encodeURIComponent(sessionTarget)}/sessions/${encodeURIComponent(id)}`)
      }
      const data = await response.json().catch(() => ({}))
      if (!response.ok) throw new Error(responseError(data, `Could not end this session (${response.status}).`))
      const result = sessionEnvelope(data)
      if (!terminalSession(result, id)) throw new Error(`The target did not confirm that the session on ${sessionTarget} ended. Check the original computer before trying again.`)
      setSession(result)
      setViewer(null)
      if (failure) setError(failure)
      setSessionMessage('The session was ended on the target computer.')
    } catch (stopError) {
      setError(stopError instanceof Error ? stopError.message : 'Could not end the session.')
    } finally {
      setStoppingSession(false)
    }
  }

  async function finishReplacement(retirePrevious: boolean) {
    if (!previous || !sessionId || (retirePrevious && (!sessionOwnsInput || !replacementPicture))) return
    const ending = retirePrevious ? previous.id : sessionId
    const base = `/api/v1/nodes/${encodeURIComponent(sessionTarget)}/sessions`
    const url = `${base}/${encodeURIComponent(ending)}`
    setStoppingSession(true)
    setError(null)
    try {
      // Re-read focus before retiring the original or cancelling a replacement.
      const current = await apiFetch(`${base}/${encodeURIComponent(sessionId)}`)
      if (!current.ok) throw new Error('Could not confirm current target focus.')
      const reported = checkedSession(await current.json(), sessionId)
      setSession(reported)
      if (retirePrevious ? reported.setup?.owns_input !== true : reported.setup?.owns_input !== false) {
        throw new Error('Target focus changed. Review the session status before continuing.')
      }
      let response = await apiFetch(`${url}/stop`, {
        method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}',
      })
      if (response.status === 409) response = await apiFetch(url)
      const data = sessionEnvelope(await response.json().catch(() => ({})))
      if (!response.ok || !terminalSession(data, ending)) {
        throw new Error('The target did not confirm that the session ended.')
      }
      if (!retirePrevious) {
        setSession({ ...previous.session, setup: previous.session.setup && { ...previous.session.setup, owns_input: false } })
        setViewer(previous.viewer)
      }
      setPrevious(null)
      setReplacementPicture(false)
      setReviewed(null)
      setSessionMessage(retirePrevious ? 'Previous session ended.' : 'Replacement closed. Original connection retained; check the target for current input focus.')
    } catch (error) {
      setError(error instanceof Error ? error.message : 'Could not end the session.')
    } finally {
      setStoppingSession(false)
    }
  }

  function downloadOffer() {
    if (!session?.offer) return
    const url = URL.createObjectURL(new Blob([JSON.stringify(session.offer)], { type: 'application/json' }))
    const link = document.createElement('a')
    link.href = url
    link.download = 'ozma-session-offer.json'
    link.click()
    window.setTimeout(() => URL.revokeObjectURL(url), 0)
  }

  return (
    <div className="mx-auto max-w-4xl space-y-8 pb-12 [overflow-wrap:anywhere] [&_:focus-visible]:outline-2 [&_:focus-visible]:outline-offset-2 [&_:focus-visible]:outline-emerald-300">
      <header className="space-y-2">
        <p className="text-sm font-medium uppercase tracking-[0.18em] text-oz-primary">Set up Ozma</p>
        <h1 className="text-3xl font-semibold text-oz-text">What would you like to do?</h1>
        <p className="max-w-2xl text-oz-muted">
          Choose an outcome first. Ozma will check the available connection paths; you do not need to choose a transport or codec.
        </p>
      </header>

      <ReceivingPanel />
      <SharingPanel />

      <section aria-label="Saved setups" className="rounded-2xl border border-oz-border bg-oz-surface p-5 sm:p-6">
        <div className="grid gap-4 sm:grid-cols-[1fr_1fr_auto] sm:items-end">
          <label className="space-y-2 text-sm text-oz-muted">
            <span className="block font-medium text-oz-text">Load a saved setup</span>
            <select value={savedSetupId} onChange={event => void loadSetup(event.target.value)} className="w-full rounded-lg border border-oz-border bg-oz-bg px-3 py-2.5 text-oz-text">
              <option value="">Start a new setup</option>
              {savedSetups.filter(item => item.setup_profile).map(item => <option key={item.id} value={item.id}>{item.name}</option>)}
            </select>
          </label>
          <label className="space-y-2 text-sm text-oz-muted">
            <span className="block font-medium text-oz-text">Setup name</span>
            <input value={setupName} onChange={event => setSetupName(event.target.value)} maxLength={120} className="w-full rounded-lg border border-oz-border bg-oz-bg px-3 py-2.5 text-oz-text" />
          </label>
          <button type="button" onClick={() => void saveSetup()} disabled={savingProfile || loading || !targetNodeId || !setupName.trim()} className="rounded-lg border border-oz-primary px-4 py-2.5 text-sm font-semibold text-oz-primary hover:bg-oz-primary/10 disabled:cursor-not-allowed disabled:opacity-40">
            {savingProfile ? 'Saving…' : savedSetupId ? 'Update saved setup' : 'Save setup'}
          </button>
        </div>
        <p className="mt-3 text-xs text-oz-muted">A saved setup remembers your goal and choices. It does not request access, grant permissions, or start a session.</p>
        {profileMessage && <p role="status" className="mt-2 text-sm text-emerald-200">{profileMessage}</p>}
      </section>

      {error && (
        <div id="setup-error" tabIndex={-1} role="alert" className="rounded-xl border border-red-500/40 bg-red-500/10 p-4 text-sm text-red-200">
          {error}
        </div>
      )}

      <section aria-labelledby="intent-entry-heading" className="rounded-2xl border border-oz-border bg-oz-surface p-5 sm:p-6">
        <h2 id="intent-entry-heading" className="text-lg font-medium text-oz-text">Describe what you want to do</h2>
        <p id="intent-entry-help" className="mt-1 text-sm text-oz-muted">
          Describe a task or ask a question. Ozma can preview routes, list loaded devices and calculate simple expressions locally. Other tasks are shown for review.
          {__OZMA_GRAPH_PREVIEW__ && import.meta.env.PROD && ' Try “Watch Atlas while controlling Vega” or “Send video from Atlas to Lounge TV and keep audio unchanged”.'}
        </p>
        {modelControls}
        {__OZMA_GRAPH_PREVIEW__ && import.meta.env.PROD && (
          <div className="mt-3 flex flex-wrap items-center gap-3 text-sm text-oz-muted">
            <label>“Here” in this tab{' '}
              <select className="bg-oz-bg p-1" value={originId} onChange={e => changeOrigin(e.target.value)}>
                <option value="">Ask me</option>
                {devices.filter(d => d.name && d.ports?.some(p => p.media_type === 'video' || p.media_type === 'audio')).map(d => (
                  <option key={d.id} value={d.id}>{d.name} ({d.id})</option>
                ))}
              </select>
            </label>
            {pictureId && <span>Viewing: {devices.find(d => d.id === pictureId)?.name ?? 'unknown computer'}</span>}
            {previousId && <span>Previously viewed: {devices.find(d => d.id === previousId)?.name ?? 'unavailable'}</span>}
            {prior && <>
              <span>Following up on a preview: {devices.find(d => d.id === prior.sourceId)?.name} → {devices.find(d => d.id === prior.displayId)?.name}</span>
            </>}
            {chosenVideoId && <span>Chosen video source: {devices.find(d => d.id === chosenVideoId)?.name ?? 'unavailable'}</span>}
            {(prior || previousId || chosenVideoId) && <button type="button" className="text-oz-primary" onClick={() => changeOrigin(originId)}>Clear context</button>}
            <ControllerContext devices={devices} useOrigin={changeOrigin} useFocus={id => { setPrior(undefined); setChosenVideoId(id) }} />
            <EndpointSettings devices={devices} userId={userId} hints={hints} originId={originId} update={(next, id) => { setHints(next); if (id !== originId) changeOrigin(id) }} />
            <ActivitySettings user={userId} activities={activities} update={setActivities} />
          </div>
        )}
        <label htmlFor="setup-intent-text" className="sr-only">Describe the outcome you want from Ozma</label>
        <textarea
          id="setup-intent-text"
          value={intentText}
          onChange={event => setIntentText(event.target.value)}
          maxLength={1000}
          rows={3}
          aria-describedby="intent-entry-help intent-preview"
          placeholder="For example: Let me watch the office computer without controlling it."
          className="mt-3 w-full resize-y rounded-lg border border-oz-border bg-oz-bg px-3 py-2.5 text-sm text-oz-text placeholder:text-oz-muted focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-oz-primary"
        />
        <div
          id="intent-preview"
          role="status"
          aria-live="polite"
          aria-atomic="true"
          className="mt-3 rounded-xl border border-oz-primary/30 bg-oz-primary/5 p-4 text-sm"
        >
          {intentPreviewPending ? (
            <p className="text-oz-muted">Checking the wording against the available built-in intents…</p>
          ) : intentText.trim() && intentPreview ? (
            <div className="space-y-2">
              <p className="font-medium text-oz-text">What Ozma thinks you want</p>
              {intentPreview.task && <div aria-label="Task classification" className="space-y-1 text-sm text-oz-muted">
                {intentPreview.task.structure !== 'Single task' && <strong>{intentPreview.task.structure}</strong>}
                {intentPreview.task.parts.map((part, index) => {
                  const step = intentPreview.plan?.[index]
                  const multi = intentPreview.task!.parts.length > 1
                  return <div key={index} className="break-words">
                    <p className="text-oz-text">{multi && `${index + 1}. `}{part.label}{part.method === 'MiniLM' && ' · MiniLM estimate'}{multi && ` — ${part.text}`}</p>
                    {step && <p>{step.dependsOn.length > 0 && `Depends on ${step.dependsOn.join(', ')} · `}{step.detail}</p>}
                  </div>
                })}
              </div>}
              {intentPreview.condition && (userId ? <ConditionalCheck key={JSON.stringify([intentText, originId, pictureId, hints])} condition={intentPreview.condition} catalog={intents} devices={devices} /> : <p>Sign in to check node conditions.</p>)}
              {userId && intentPreview.task && intentPreview.plan && !intentPreview.plan[0]?.result && <StatusCheck key={intentText} task={intentPreview.task} devices={devices} hints={hints} />}
              {intentPreview.delta || intentPreview.question ? <PreviewConversation initial={intentPreview} devices={devices} catalog={intents}
                context={{ originId, pictureId, previousId, prior, chosenVideoId, hints }} discard={() => setIntentText('')}
                follow={(sourceId, displayId) => {
                  setPrior({ sourceId, displayId })
                  setChosenVideoId('')
                  setIntentText('')
                  document.getElementById('setup-intent-text')?.focus()
                }} /> : <p className="text-oz-muted">{intentPreview.summary}</p>}
              {intentPreview.proposals && (
                <ul aria-label="Proposed graph operations" className="space-y-2">
                  {intentPreview.proposals.map(({ device, intent }) => (
                    <li key={device.id} className="rounded-lg bg-oz-bg p-3">
                      <strong>{displayName(device)}</strong> · <code className="text-oz-primary">{intent}</code>
                      <p className="text-oz-muted">{intents[intent] && streamPreview(intents[intent])}</p>
                    </li>
                  ))}
                </ul>
              )}
              {intentPreview.signals.length > 0 && (
                <p className="text-xs text-oz-muted">{intentPreview.source === 'local-model' ? 'Model signal' : 'Rule signal'}: {intentPreview.signals.join(' ')}</p>
              )}
              {intentPreview.intentName && intents[intentPreview.intentName] && (
                <>
                  <p className="text-oz-text">
                    Suggested graph intent: <code className="text-oz-primary">{intentPreview.intentName}</code>
                  </p>
                  <p className="text-oz-muted">Streams: {streamPreview(intents[intentPreview.intentName])}</p>
                </>
              )}
              {intentPreview.matchedTarget && (
                <p className="text-oz-muted">I noticed “{displayName(intentPreview.matchedTarget)}” in your wording. The selected computer is unchanged.</p>
              )}
              {!intentPreview.delta && !intentPreview.question && <p className="text-xs text-oz-muted">
                {intentPreview.proposals ? 'Local graph preview.' : intentPreview.source === 'local-model' ? 'Local model preview.' : 'Local rule-based fallback.'} It does not change your selected goal or computer, check a route, request access, or start a session.
              </p>}
            </div>
          ) : intentText.trim() ? (
            <div>
              <p className="font-medium text-oz-text">What Ozma thinks you want</p>
              <p className="mt-1 text-oz-muted">The local preview could not map that wording to a supported built-in routing intent.</p>
              <p className="mt-2 text-xs text-oz-muted">The local preview is uncertain. Your goal and computer choices have not changed.</p>
            </div>
          ) : (
            <p className="text-sm text-oz-muted">As you type, the local preview will explain the closest supported graph intent. You can still choose every setup option manually below.</p>
          )}
        </div>
      </section>

      <section aria-labelledby="goal-heading" className="space-y-3">
        <h2 id="goal-heading" className="text-lg font-medium text-oz-text">Choose a goal</h2>
        <div className="grid gap-3 md:grid-cols-2">
          {GOALS.map(item => {
            const chosen = item.id === selectedGoal
            return (
              <button
                key={item.id}
                type="button"
                aria-pressed={chosen}
                onClick={() => chooseGoal(item.id)}
                className={`min-h-40 rounded-2xl border p-5 text-left transition-colors ${chosen ? 'border-oz-primary bg-oz-primary/10 ring-1 ring-oz-primary/50' : 'border-oz-border bg-oz-surface hover:border-oz-primary/60'}`}
              >
                <span className="mb-4 flex h-10 w-10 items-center justify-center rounded-xl bg-oz-bg text-xl text-oz-primary" aria-hidden="true">{item.icon}</span>
                <span className="block font-semibold text-oz-text">{item.title}</span>
                <span className="mt-2 block text-sm leading-relaxed text-oz-muted">{item.description}</span>
              </button>
            )
          })}
        </div>
        <div className="mt-3 grid gap-3 md:grid-cols-2">
          <button
            type="button"
            aria-expanded={showInboundInstructions}
            onClick={() => setShowInboundInstructions(value => !value)}
            className="rounded-2xl border border-oz-border bg-oz-surface p-5 text-left transition-colors hover:border-oz-primary/60 focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-oz-primary"
          >
            <span className="mb-3 flex h-10 w-10 items-center justify-center rounded-xl bg-oz-bg text-xl text-oz-primary" aria-hidden="true">⇢</span>
            <span className="block font-semibold text-oz-text">Have another computer connect to this one</span>
            <span className="mt-2 block text-sm leading-relaxed text-oz-muted">Start from the other computer, then review its access request here.</span>
          </button>
          {showInboundInstructions && (
            <div role="region" aria-label="Allow another computer to connect" className="rounded-2xl border border-oz-primary/30 bg-oz-primary/5 p-5 text-sm leading-relaxed text-oz-muted">
              <p className="font-medium text-oz-text">The other computer starts the setup</p>
              <ol className="mt-2 list-decimal space-y-1 pl-5">
                <li>On that computer, open Ozma setup and choose <span className="text-oz-text">Control another computer</span>.</li>
                <li>Select this computer as the target and request access.</li>
                <li>Here, right-click the Ozma tray icon and choose <span className="text-oz-text">Review access on this computer</span>.</li>
              </ol>
              <p className="mt-2 text-xs">This setup page only sends requests as the signed-in controller. The target reviews and approves each request here.</p>
            </div>
          )}
        </div>
      </section>

      <section aria-labelledby="machines-heading" className="rounded-2xl border border-oz-border bg-oz-surface p-5 sm:p-6">
        <div className="mb-5">
          <h2 id="machines-heading" tabIndex={-1} className="text-lg font-medium text-oz-text">Which computer do you want to use?</h2>
          <p className="mt-1 text-sm text-oz-muted">Choose the computer Ozma should connect to. Availability checks start from {routeCheckSourceLabel}.</p>
          {source !== 'controller' && !routeCheckSource && <p role="status" className="mt-2 text-sm text-amber-100">This saved starting computer is unavailable. Open Expert to choose another starting point before checking availability.</p>}
        </div>
        {loading ? (
          <p className="text-sm text-oz-muted">Looking for connected computers…</p>
        ) : endpointOptions.length === 0 ? (
          <div className="rounded-xl border border-amber-400/30 bg-amber-400/5 p-4 text-sm text-amber-100">
            No configured Ozma endpoints are available yet. Connect a computer to Ozma, then return here to check a setup.
          </div>
        ) : (
          <div className="grid gap-4 md:grid-cols-2">
            <label className="space-y-2 text-sm text-oz-muted md:max-w-xl">
              <span className="block font-medium text-oz-text">Computer</span>
              <select value={destination} onChange={event => { setDestination(event.target.value) }} className="w-full rounded-lg border border-oz-border bg-oz-bg px-3 py-2.5 text-oz-text focus:outline-none focus:ring-2 focus:ring-oz-primary">
                <option value="">Choose a computer</option>
                {endpointOptions.map(device => <option key={device.id} value={device.id}>{displayName(device)}</option>)}
              </select>
            </label>
          </div>
        )}
        <div className="mt-5 flex flex-wrap items-center gap-3">
          <button
            type="button"
            onClick={() => void checkSetup()}
            disabled={loading || checking || requesting || !!recovery || sessionOpen || !!previous || !targetNodeId || !source}
            className="rounded-lg bg-oz-primary px-4 py-2.5 text-sm font-semibold text-white transition-opacity hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-40"
          >
            {checking ? 'Checking…' : 'Check if Ozma can do this'}
          </button>
          <span className="text-xs text-oz-muted">{recovery || sessionOpen || previous ? <a href="#review-heading" className="underline">Resolve the earlier access request in Permission review</a> : 'Ozma checks whether your goal is available for this computer. You can request access after reviewing the setup.'}</span>
        </div>
        {detailLevel === 'expert' && (
          <details className="mt-4 rounded-xl border border-oz-border bg-oz-bg p-4">
            <summary className="cursor-pointer text-sm font-medium text-oz-text">Advanced route check</summary>
            <p className="mt-2 text-xs leading-relaxed text-oz-muted">The native plan starts at this Ozma controller. A saved profile from another endpoint needs to be updated before it can be used here.</p>
            <label className="mt-3 block max-w-xl space-y-2 text-sm text-oz-muted">
              <span className="block font-medium text-oz-text">Check availability from</span>
              <select value={source} onChange={event => { setSource(event.target.value) }} className="w-full rounded-lg border border-oz-border bg-oz-surface px-3 py-2.5 text-oz-text focus:outline-none focus:ring-2 focus:ring-oz-primary">
                <option value="controller">This Ozma controller</option>
                {source !== 'controller' && <option value={source}>{routeCheckSourceLabel}</option>}
              </select>
            </label>
          </details>
        )}
      </section>

      <section aria-labelledby="detail-level-heading" className="rounded-2xl border border-oz-border bg-oz-surface p-5 sm:p-6">
        <div className="mb-5">
          <p className="text-xs font-medium uppercase tracking-wider text-oz-primary">Choose your level of detail</p>
          <h2 id="detail-level-heading" className="mt-1 text-lg font-medium text-oz-text">Start simple, open more controls when you need them</h2>
          <p className="mt-1 text-sm text-oz-muted">The same goal stays selected at every level. More detail reveals choices; it does not silently grant extra access.</p>
          <button type="button" onClick={resetToRecommended} className="mt-3 rounded-lg border border-oz-border px-3 py-2 text-sm font-medium text-oz-muted hover:border-oz-primary/50 hover:text-oz-text focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-oz-primary">
            Restore recommended choices
          </button>
        </div>
        <div role="group" aria-label="Configuration detail" className="mb-5 flex flex-wrap gap-2">
          {([
            ['simple', 'Simple', 'Choose an outcome'],
            ['guided', 'Guided', 'Choose what to share'],
            ['fine', 'Fine-tune', 'More supported controls'],
            ['expert', 'Expert', 'Limits and decision details'],
          ] as const).map(([level, label, description]) => (
            <button
              key={level}
              type="button"
              aria-pressed={detailLevel === level}
              onClick={() => setDetailLevel(level)}
              className={`rounded-xl border px-4 py-2.5 text-left ${detailLevel === level ? 'border-oz-primary bg-oz-primary/10 text-oz-text' : 'border-oz-border bg-oz-bg text-oz-muted hover:border-oz-primary/50'}`}
            >
              <span className="block text-sm font-semibold">{label}</span>
              <span className="mt-0.5 block text-xs">{description}</span>
            </button>
          ))}
        </div>
        <p className="-mt-3 mb-4 text-xs leading-relaxed text-oz-muted">Choose how much setup detail to see. Opening or closing this view does not change your goal or grant access. Restore recommended choices resets supported session settings without changing your goal or detail level. More image settings will appear here when this connection can apply them.</p>

        {detailLevel === 'simple' ? (
          <div className="rounded-xl border border-oz-border bg-oz-bg p-4 text-sm">
            <p className="font-medium text-oz-text">Recommended for “{goal.title}”</p>
            <p className="mt-1 text-oz-muted">{control ? 'Keyboard and mouse control' : 'No keyboard or mouse input'}{audio ? ' and audio' : ''}. View access is required.</p>
            <button type="button" onClick={() => setDetailLevel('guided')} className="mt-3 text-sm font-medium text-oz-primary hover:underline">Choose capabilities</button>
          </div>
        ) : (
          <div className="grid gap-3 sm:grid-cols-2">
            <div className="flex items-center justify-between gap-4 rounded-xl border border-oz-border bg-oz-bg p-4">
              <div><p className="font-medium text-oz-text">View the computer</p><p className="mt-1 text-xs text-oz-muted">Required to see the remote screen.</p></div>
              <span className="rounded-full bg-emerald-400/10 px-2.5 py-1 text-xs font-semibold text-emerald-200">Required</span>
            </div>
            <CapabilityToggle title="Keyboard and mouse" detail="Send input to the remote computer." checked={control} onChange={value => { setControl(value) }} />
            <CapabilityToggle title="Listen to audio" detail="Receive sound from the remote computer." checked={audio} onChange={value => { setAudio(value); if (!value) setMicrophone(false) }} />
          </div>
        )}

        {(detailLevel === 'fine' || detailLevel === 'expert') && (
          <div className="mt-3 grid gap-3 sm:grid-cols-2">
            <CapabilityToggle title="Send microphone audio" detail="Share this device’s microphone with the session." checked={microphone} onChange={value => { setMicrophone(value) }} disabled={!audio} />
            <CapabilityToggle title="Clipboard" detail="Allow reading and writing clipboard content." checked={clipboard} onChange={value => { setClipboard(value) }} />
            <label className="rounded-xl border border-oz-border bg-oz-bg p-4 text-sm">
              <span className="block font-medium text-oz-text">Motion smoothness</span>
              <span className="mt-1 block text-xs text-oz-muted">Set a frame-rate ceiling for this session. A higher ceiling makes fast movement smoother; the actual rate can be lower.</span>
              <select value={maxFps} onChange={event => { setMaxFps(Number(event.target.value) as 15 | 24 | 30) }} className="mt-3 w-full rounded-lg border border-oz-border bg-oz-surface px-3 py-2 text-oz-text">
                <option value={15}>Lower motion rate · 15 frames per second</option>
                <option value={24}>Balanced · 24 frames per second</option>
                <option value={30}>Smoother motion · 30 frames per second</option>
              </select>
            </label>
            <label className="rounded-xl border border-oz-border bg-oz-bg p-4 text-sm">
              <span className="block font-medium text-oz-text">Image detail and data use</span>
              <span className="mt-1 block text-xs text-oz-muted">Set the most data this session can use for video. Higher limits can preserve more picture detail; actual use may be lower.</span>
              <select value={maxBitrateKbps} onChange={event => { setMaxBitrateKbps(Number(event.target.value) as 1000 | 2000 | 4000) }} className="mt-3 w-full rounded-lg border border-oz-border bg-oz-surface px-3 py-2 text-oz-text">
                <option value={1000}>Use less data · up to 1 Mbps</option>
                <option value={2000}>Balanced · up to 2 Mbps</option>
                <option value={4000}>More picture detail · up to 4 Mbps</option>
              </select>
            </label>
            <label className="rounded-xl border border-oz-border bg-oz-bg p-4 text-sm sm:col-span-2">
              <span className="block font-medium text-oz-text">Session access duration</span>
              <span className="mt-1 block text-xs text-oz-muted">How long this access request remains valid.</span>
              <select value={sessionLength} onChange={event => { setSessionLength(Number(event.target.value)) }} className="mt-3 w-full max-w-xs rounded-lg border border-oz-border bg-oz-surface px-3 py-2 text-oz-text">
                <option value={900}>15 minutes</option>
                <option value={3600}>1 hour</option>
                <option value={14400}>4 hours</option>
                <option value={28800}>8 hours</option>
                {![900, 3600, 14400, 28800].includes(sessionLength) && <option value={sessionLength}>{sessionLength} seconds (saved setup)</option>}
              </select>
            </label>
          </div>
        )}

        {(detailLevel === 'fine' || detailLevel === 'expert') && (
          <div className="mt-3 rounded-xl border border-amber-400/25 bg-amber-400/5 p-4 text-sm text-amber-100">
            <p className="font-medium">Some image-quality options are unavailable for this connection</p>
            <p className="mt-1 text-xs leading-relaxed">Motion rate and a video data ceiling are available above. Resolution, quality regions, and foveation cannot be set through this connection yet. Foveation is an advanced image-quality choice: it prioritizes detail near a gaze or focus region and spends less detail on the periphery. These options will become selectable when the connection can apply them and report the effective result.</p>
          </div>
        )}

        {detailLevel === 'expert' && (
          <div className="mt-4 space-y-3 rounded-xl border border-oz-border bg-oz-bg p-4 text-sm">
            <p className="font-medium text-oz-text">What this runtime can apply</p>
            <p className="text-oz-muted">This native plan supports picture and optional keyboard/mouse. Audio, microphone, and clipboard requests require another session path. The node reports what it actually grants and the effective result.</p>
            <p className="text-xs text-oz-muted">Selecting a more detailed view reveals controls and explanations; it does not make unsupported settings active.</p>
            <p className="text-xs text-oz-muted">File transfer, USB, power actions, and commands are also unavailable in this session setup.</p>
          </div>
        )}
      </section>

      <section aria-labelledby="preview-heading" className="rounded-2xl border border-oz-border bg-oz-surface p-5 sm:p-6">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div>
            <p className="text-xs font-medium uppercase tracking-wider text-oz-primary">Setup preview</p>
            <h2 id="preview-heading" className="mt-1 text-xl font-semibold text-oz-text">{goal.title}</h2>
            <p className="mt-2 max-w-2xl text-sm text-oz-muted">{goal.description}</p>
          </div>
        </div>
        <div id="setup-preview" tabIndex={-1} role="region" aria-label="Setup preview" className="mt-4 space-y-2 text-sm text-oz-muted" aria-live="polite">
          {(recovery || sessionOpen || previous) && !candidate ? <p>Resolve the earlier access request below before checking a new plan.</p> : candidate ? <>
            <p>Selected route: {candidate.browser ? 'Browser WebTransport' : 'Native QUIC (separate Ozma client)'} · {candidate.capture_name}</p>
            <p id="setup-target">Target: <code>{candidate.plan.alternatives[0].target.resource_id}</code> · Scope: <code>{candidate.plan.scope}</code></p>
            <p>Required: {candidate.plan.requirements.map(item => item.id).join(', ')} · Permission ceiling: {candidate.plan.required_grants.join(', ')}</p>
            {candidate.expected_input_owner && <p>Replaces {candidate.expected_input_owner}. Uses flattened video and requires a separate input transfer on the target.</p>}
            {requesting ? <p>Waiting for a response from the controller.</p>
              : recovery ? <p>Follow the recovery steps in Permission review. Ozma will not check this request automatically.</p>
              : expired ? <p id="setup-expired" tabIndex={-1}>This preview expired. {candidate.expected_input_owner ? 'Review a replacement plan again.' : <a href="#machines-heading" className="underline">Return to computer selection to check a fresh plan.</a>}</p>
              : <p>Approve and start before {new Date(candidate.plan.expires_at).toLocaleTimeString()}. The target still decides whether to grant access.</p>}
          </> : <p>Check the target's native route to review a plan for these choices.</p>}
        </div>
      </section>

      <section aria-labelledby="review-heading" className="rounded-2xl border border-oz-border bg-oz-surface p-5 sm:p-6">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div>
            <p className="text-xs font-medium uppercase tracking-wider text-oz-primary">Permission review</p>
            <h2 id="review-heading" tabIndex={-1} className="mt-1 text-lg font-medium text-oz-text">Check what will be allowed</h2>
            <p className="mt-1 text-sm text-oz-muted">The target computer may need someone there to approve access. The request asks for an activity indicator, but this session path does not confirm whether the target displays one. This request does not start the session or save a reusable profile.</p>
          </div>
          <button
            type="button"
            id="setup-accept"
            aria-describedby={candidate ? 'setup-target' : undefined}
            onClick={() => void requestAccess()}
            disabled={requesting || checking || !!recovery || expired || !candidate || !canAccept || session?.setup?.feedback.plan_id === candidate.plan.plan_id}
            className="rounded-lg bg-oz-primary px-4 py-2.5 text-sm font-semibold text-zinc-950 transition-opacity hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-40"
          >
            {requesting ? 'Checking with computer…' : candidate?.expected_input_owner ? 'Accept replacement plan' : 'Accept plan and request access'}
          </button>
        </div>

        {requesting && <p role="status" className="mt-3 text-sm text-amber-100">Waiting for <strong>{requestTarget}</strong>. The request may already have arrived. Do not submit another request while waiting.</p>}
        {recovery && !requesting && <SetupRecovery recovery={recovery} expired={expired} canRetry={canAccept}
          onRetry={() => void requestAccess(true)} onResolve={resolveRecovery} />}
        {!targetNodeId && <p className="mt-3 text-xs text-amber-100">Choose a connected computer above to request access.</p>}
        <div className="mt-5 grid gap-5 md:grid-cols-2">
          <PermissionSummary title="Selected / requested" permissions={requestedPermissions} />
          <div>
            <h3 className="text-xs font-semibold uppercase tracking-wider text-oz-muted">Permissions recorded for this request</h3>
            {grantedPermissions ? <PermissionSummary permissions={grantedPermissions} /> : <p className="mt-2 text-sm text-oz-muted">
              {sessionId ? 'The target did not report permissions for this request.' : 'No session request has been confirmed.'}
            </p>}
          </div>
        </div>
        <p className="mt-3 text-sm text-oz-muted">Motion preference: up to {maxFps} frames per second. Video data ceiling: up to {maxBitrateKbps / 1000} Mbps.</p>

        <div className="mt-5 border-t border-oz-border pt-4" aria-live="polite">
          <h3 className="text-xs font-semibold uppercase tracking-wider text-oz-muted">Node policy evaluation</h3>
          {!session ? (
            <p className="mt-2 text-sm text-oz-muted">{recovery || requesting ? 'Effective permissions are unconfirmed.' : 'Not evaluated yet. Request access to ask the node for the effective permissions.'}</p>
          ) : effectivePermissions ? (
            <>
              <PermissionSummary permissions={effectivePermissions} />
              {session.aperture?.limiting?.length ? <LimitingSummary receipt={session.aperture} /> : <p className="mt-3 text-sm text-emerald-200">The target policy receipt records the session's permission ceiling. Approval and activation status are shown below.</p>}
            </>
          ) : (
            <p className="mt-2 text-sm text-amber-100">The node did not return an aperture receipt. Effective access is unconfirmed; this request must not be treated as granted.</p>
          )}
          {session?.session?.state && (
            <div className="mt-3 space-y-2">
              <p id="setup-request-state" tabIndex={-1} className="text-xs text-oz-muted">
                Request target: <strong className="text-oz-text">{sessionTarget}</strong>.{' '}
                Request state: <span className="text-oz-text">{friendlyState(session.session.state)}</span>.{' '}
                {sessionState === 'pending_consent'
                  ? 'Approve this request on the target computer before starting it here.'
                  : sessionState === 'preparing'
                    ? 'The target approved this request. Start it here when you are ready.'
                    : ['ready', 'streaming', 'degraded'].includes(sessionState)
                      ? 'The session is ready; this status does not confirm that media or input is connected.'
                      : 'This request is not currently active.'}
              </p>
              <div className="flex flex-wrap gap-2">
                {sessionState === 'pending_consent' && <button type="button" onClick={() => void refreshSession()} disabled={refreshingSession || startingSession || stoppingSession} className="rounded-lg border border-oz-border px-3 py-2 text-xs font-medium text-oz-text hover:border-oz-primary disabled:opacity-50">{refreshingSession ? 'Refreshing…' : 'Refresh approval status'}</button>}
                {canStartApprovedSession && <button type="button" onClick={() => void startSession()} disabled={startingSession || refreshingSession || stoppingSession} className="rounded-lg bg-oz-primary px-3 py-2 text-xs font-semibold text-white disabled:opacity-50">{startingSession ? 'Starting…' : 'Start approved session'}</button>}
                {['ready', 'streaming', 'degraded'].includes(sessionState) && (
                  <button type="button" onClick={() => void refreshSession()} disabled={refreshingSession || startingSession || stoppingSession} className="rounded-lg border border-oz-border px-3 py-2 text-xs font-medium text-oz-text hover:border-oz-primary disabled:opacity-50">{refreshingSession ? 'Refreshing…' : 'Refresh session status'}</button>
                )}
                {sessionOpen && !previous && <button type="button" onClick={() => void stopSession()} disabled={stoppingSession || startingSession || refreshingSession || requesting || checking} className="rounded-lg border border-red-400/40 px-3 py-2 text-xs font-medium text-red-200 hover:border-red-300 disabled:opacity-50">{stoppingSession ? 'Ending…' : 'End session'}</button>}
                {sessionOpen && !sessionBrowser && session.offer && <button type="button" onClick={downloadOffer} className="rounded-lg border border-oz-border px-3 py-2 text-xs font-medium text-oz-text">Download native offer</button>}
              </div>
              {sessionMessage && <p role="status" className="text-xs text-emerald-200">{sessionMessage}</p>}
            </div>
          )}
          {canPrepareReplacement && <button type="button" disabled={checking || requesting || !!recovery || stoppingSession} onClick={() => void checkReplacement()} className="mt-3 rounded-lg border border-oz-border px-3 py-2 text-xs">Review replacement plan</button>}
          {previous && <div className="mt-3 space-y-2 text-sm">
            <p>Current session: {previous.id}. Replacement: {sessionId}.</p>
            <p>{sessionOwnsInput ? 'The target reports that the replacement owns input.' : replacementPicture
              ? 'Check that the replacement shows the intended picture. On the target, open its local access review and explicitly transfer input to the replacement.'
              : 'The original session remains open while the replacement is approved and prepared.'}</p>
            <button type="button" disabled={stoppingSession || startingSession || !sessionOwnsInput || !replacementPicture} onClick={() => void finishReplacement(true)} className="mr-2 rounded-lg border border-oz-border px-3 py-2 text-xs disabled:opacity-50">End previous session</button>
            <button type="button" disabled={stoppingSession || startingSession || sessionOwnsInput} onClick={() => void finishReplacement(false)} className="rounded-lg border border-oz-border px-3 py-2 text-xs disabled:opacity-50">Cancel replacement</button>
          </div>}
          <div>
            {[previous && { id: previous.id, viewer: previous.viewer, original: true },
              viewer && sessionOpen && sessionId && { id: sessionId, viewer, original: false }].map(entry => entry && (
              <SetupViewer key={entry.id} {...entry.viewer}
                control={entry.original ? session?.setup?.previous_owns_input === true : entry.viewer.control && sessionOwnsInput && (!previous || replacementPicture)}
                label={previous ? entry.original ? 'Previous picture' : 'Replacement picture' : 'Remote picture'}
                onPicture={ready => {
                  if (previous && !entry.original) setReplacementPicture(ready)
                  if (__OZMA_GRAPH_PREVIEW__ && import.meta.env.PROD) {
                    setHistory(h => pictureEvent(h, { session: entry.id, sourceId: `node:${sessionTarget}` }, ready))
                  }
                }}
                onFailure={reason => previous ? setError(reason) : void stopSession(reason)} />
            ))}
          </div>
          {session?.setup?.residuals?.map(item => <p key={item.requirement} className="mt-2 text-xs text-amber-100">
            {item.requirement}: {item.reason} {item.recourse}
          </p>)}
          {session && (
            <div className="mt-4 rounded-lg border border-oz-border bg-oz-bg p-3 text-sm">
              <h3 className="text-xs font-semibold uppercase tracking-wider text-oz-muted">Image quality limits</h3>
              {session.quality?.effective?.max_fps ? (
                <p className="mt-2 text-oz-text">
                  Frame-rate ceiling: {session.quality.effective.max_fps} frames per second
                  {session.quality.requested?.max_fps && session.quality.requested.max_fps !== session.quality.effective.max_fps
                    ? ` (requested ${session.quality.requested.max_fps}; limited by ${session.quality.limiting?.find(item => item.max_fps !== undefined)?.source ?? 'the target encoder'})`
                    : ' (accepted by the target encoder)'}.
                </p>
              ) : (
                <p className="mt-2 text-amber-100">The target did not report the effective frame-rate ceiling. Do not assume the requested value was applied.</p>
              )}
              {session.quality?.effective?.max_bitrate_kbps ? (
                <p className="mt-2 text-oz-text">
                  Video data ceiling: {session.quality.effective.max_bitrate_kbps / 1000} Mbps
                  {session.quality.requested?.max_bitrate_kbps && session.quality.requested.max_bitrate_kbps !== session.quality.effective.max_bitrate_kbps
                    ? ` (requested ${session.quality.requested.max_bitrate_kbps / 1000} Mbps; limited by ${session.quality.limiting?.find(item => item.max_bitrate_kbps !== undefined)?.source ?? 'the target node'})`
                    : ' (accepted by the target node)'}.
                </p>
              ) : (
                <p className="mt-2 text-amber-100">The target did not report the effective video data ceiling. Do not assume the requested value was applied.</p>
              )}
            </div>
          )}
        </div>

        {detailLevel === 'expert' && session?.session?.id && (
          <details className="mt-4 rounded-lg border border-oz-border p-3 text-xs text-oz-muted">
            <summary className="cursor-pointer font-medium text-oz-text">Expert session details</summary>
            <p className="mt-2 break-all">Session reference: {session.session.id}</p>
            {session.setup && <p>Plan: {session.setup.feedback.plan_id} · Selected: {session.setup.feedback.alternative_id}</p>}
          </details>
        )}
      </section>

      {detailLevel === 'expert' && (
        <details className="rounded-xl border border-oz-border bg-oz-surface/60 p-4 text-sm text-oz-muted">
          <summary className="cursor-pointer font-medium text-oz-text">Expert configuration details</summary>
          <div className="mt-3 space-y-2">
            <p>Routing profile: <code className="text-oz-primary">{routingIntent}</code>{intent?.description ? ` — ${intent.description}` : ''}</p>
            <p>Session access requests are evaluated by the node. Saved setup profiles preserve intent, motion and video-data preferences, and detail level, but do not grant access or start a session. The target reports effective frame-rate and video-data ceilings. Resolution, quality-region, and foveation settings are not sent by this session path.</p>
            {session?.aperture?.policy_version && <p>Permission receipt: <code>{session.aperture.policy_version}</code>{session.aperture.input_hash ? <> · reference <code>{session.aperture.input_hash}</code></> : null}</p>}
            {session?.quality?.policy_receipt?.policy_version && <p>Quality receipt: <code>{session.quality.policy_receipt.policy_version}</code>{session.quality.policy_receipt.input_hash ? <> · reference <code>{session.quality.policy_receipt.input_hash}</code></> : null}</p>}
          </div>
        </details>
      )}
    </div>
  )
}

function CapabilityToggle({
  title,
  detail,
  checked,
  onChange,
  disabled = false,
}: {
  title: string
  detail: string
  checked: boolean
  onChange: (checked: boolean) => void
  disabled?: boolean
}) {
  return (
    <label className={`flex items-center justify-between gap-4 rounded-xl border border-oz-border bg-oz-bg p-4 ${disabled ? 'cursor-not-allowed opacity-50' : 'cursor-pointer'}`}>
      <span>
        <span className="block font-medium text-oz-text">{title}</span>
        <span className="mt-1 block text-xs text-oz-muted">{detail}</span>
      </span>
      <input type="checkbox" checked={checked} disabled={disabled} onChange={event => onChange(event.target.checked)} className="h-4 w-4 accent-emerald-400" />
    </label>
  )
}

function PermissionSummary({ title, permissions }: { title?: string; permissions: string[] }) {
  return (
    <div>
      {title && <h3 className="text-xs font-semibold uppercase tracking-wider text-oz-muted">{title}</h3>}
      {permissions.length ? (
        <ul className="mt-2 flex flex-wrap gap-2">
          {permissions.map(permission => (
            <li key={permission} className="rounded-lg border border-emerald-400/25 bg-emerald-400/5 px-2.5 py-1.5 text-xs text-emerald-100">
              {PERMISSION_LABELS[permission as PermissionName] ?? 'Additional capability'}
            </li>
          ))}
        </ul>
      ) : <p className="mt-2 text-sm text-oz-muted">No capabilities are reported.</p>}
    </div>
  )
}

function LimitingSummary({ receipt }: { receipt: ApertureReceipt }) {
  const frames = [...new Set((receipt.limiting ?? []).map(item => item.frame).filter((frame): frame is string => Boolean(frame)))]
  const recourse = receipt.recourse
  return (
    <div className="mt-3 rounded-lg border border-amber-400/25 bg-amber-400/5 p-3 text-sm text-amber-100">
      <p>Some requested access is limited by the current node policy{frames.length ? ` (${frames.map(frame => frame === 'session-grant' ? 'session grant' : frame).join(', ')})` : ''}.</p>
      {recourse && <p className="mt-1">{recourse === 'escalate' ? 'An operator or device policy change is needed.' : recourse === 'propose' ? 'The other participant must approve a change.' : 'You can change your selection and request again.'}</p>}
    </div>
  )
}
