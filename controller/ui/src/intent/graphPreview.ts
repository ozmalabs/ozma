import type { SemanticPreview } from './localSemanticPreview'
import { portCount } from './entities'
import { compose, type Operation as Transform } from './operations'
import type { CompactPreview } from './compactPreview'
import { planEdit } from './proposalEdit'
import { evaluateCondition, evaluateRoom, type Condition } from './conditionalVideo'
import { contextGraph, endpointResolver, describeBinding, type Endpoint as Device, type BindingEvidence, type RequestContext, type Substrate } from './contextGraph'
export type { RequestContext } from './contextGraph'

type Catalog = Record<string, { name: string; streams?: Array<{ media_type: string; required?: boolean }> }>
type Operation = 'observe' | 'control' | 'preview' | 'desktop'
type Medium = 'video' | 'audio' | 'hid'
export type StreamProposal = {
  medium: Medium; source: Device; destination: Device; intent: 'observe' | 'fidelity_audio' | 'control'
  evidence: { source: BindingEvidence; destination: BindingEvidence }
  explanation: string
}
type Draft = { text: string; base?: GraphPreview['delta']; subject?: Device; target?: Device; answers?: Record<string, string> }
function bindingSnapshot(devices: Device[], context: RequestContext) {
  return JSON.stringify([devices.map(d => [d.id, d.name, d.location?.physical,
    d.ports?.map(p => [p.direction, p.media_type])]), context.originId, context.pictureId, context.previousId,
    context.chosenVideoId, context.prior?.sourceId, context.prior?.displayId, context.hints])
}
export type GraphPreview = SemanticPreview & {
  discarded?: boolean
  question?: { choices: Device[]; slot: string; draft: Draft; snapshot: string }
  proposals?: Array<{ device: Device; intent: Operation }>
  delta?: { streams: StreamProposal[]; preserve: Medium[]; focusId?: string }
}
type Runtime = { default(): Promise<unknown>; WasmSubstrate: new () => Substrate }
let runtime: Promise<Runtime> | undefined
async function load() {
  const url = `${import.meta.env.BASE_URL}vendor/ocelot/substrate_wasm.js`
  const api: Runtime = await import(/* @vite-ignore */ url)
  await api.default()
  return api
}

export function prepareGraphPreview() {
  runtime ??= load()
  return runtime
}

const operations: Operation[] = ['observe', 'control', 'preview', 'desktop']
const requiresInput = (op: Operation) => op === 'control' || op === 'desktop'
const profiles = { video: 'observe', audio: 'fidelity_audio', hid: 'control' } as const
const media = Object.keys(profiles) as Medium[]

// Source and destination have separate semantic roles even when both are devices.
// The only effect here is constructing a proposal. Ocelot admits its edge below.
type StreamFacts = {
  from: Device; to: Device; source: Device; sink: Device
  catalog: Catalog; profile: StreamProposal['intent']; proposal: StreamProposal
}
function planStream(devices: Device[], catalog: Catalog, medium: Medium, from: Device, to: Device,
  evidence: StreamProposal['evidence'], explanation: string) {
  const intent = profiles[medium]
  const bind = (device: Device, direction: string) => {
    const matches = devices.filter(d => d.id === device.id)
    const current = matches[0]
    if (matches.length === 1 && current.name && current.name === device.name && portCount(current, medium, direction) === 1) return current
  }
  const adapters: Transform<StreamFacts>[] = [
    { name: 'resolve source', inputs: ['from'], output: 'source', effect: 'local', requires: [],
      run: d => bind(d as Device, 'source') },
    { name: 'resolve sink', inputs: ['to'], output: 'sink', effect: 'local', requires: [],
      run: d => bind(d as Device, 'sink') },
    { name: 'resolve profile', inputs: ['catalog'], output: 'profile', effect: 'local', requires: [],
      run: c => {
        const profile = (c as Catalog)[intent]
        return profile?.name === intent && profile.streams?.some(s => s.required === true && s.media_type === medium) ? intent : undefined
      } },
  ]
  const result = compose<StreamFacts>({ name: 'propose stream', inputs: ['source', 'sink', 'profile'], output: 'proposal',
    effect: 'local', requires: [], run: (a, b, profile) => {
      const source = a as Device, destination = b as Device
      if (source.id === destination.id || profile !== intent) return
      return { source, destination, medium, intent, evidence, explanation }
    } }, adapters, [{id:1,type:'from',value:from}, {id:2,type:'to',value:to}, {id:3,type:'catalog',value:catalog}], new Set())
  return 'value' in result ? result.value as StreamProposal : undefined
}
const streamSeed = JSON.stringify({
  id: 'ozma-stream-preview', version: '1.0.0',
  productions: media.map(medium => ({
    src: { type: 'Device', var: 'source' }, edge_type: medium, tgt: { type: 'Device', var: 'destination' },
    where: { type: 'And', items: ['source', 'destination'].map(side => ({
      type: 'Eq', a: { type: 'Attr', node: { type: 'Var', name: side }, key: `${medium}_${side}` }, b: { type: 'Lit', value: true },
    })) },
    weight: { type: 'Lit', value: 1 }, provenance: 'ozma:stream-preview-v1',
  })),
})

export async function conditionalPreview(condition: Condition, catalog: Catalog, devices: Device[],
  observations: Parameters<typeof evaluateCondition>[2][], started: number) {
  const api = await prepareGraphPreview()
  const graph = new api.WasmSubstrate()
  try {
    const elapsed = performance.now() - started
    const decision = 'nodes' in condition ? evaluateRoom(graph, condition, observations, elapsed)
      : evaluateCondition(graph, condition, observations[0], condition.rule.kind === 'below' ? observations[0] : observations[1], elapsed)
    if (!decision.validMs || !decision.source || !condition.display) return { ...decision, delta: undefined }
    const source = decision.source, destination = condition.display
    const preview = streamDelta(graph, '', devices, catalog, {}, false, { text: '', base: { preserve: [], streams: [{
      source, destination, medium: 'video', intent: 'observe', evidence: { source: 'conditional', destination: 'origin' },
      explanation: `Condition matched: ${source.name} → Request origin: ${destination.name}`,
    }] } })
    return { ...decision, delta: preview.delta, message: preview.delta ? decision.message : preview.summary }
  } finally { graph.free() }
}

// Map surface forms to slots before binding. Never fill an input endpoint by inference.
function parseStream(part: string) {
  const keep = /^(?:(?:keep|leave) (?:the |my )?(audio|sound|video|input|keyboard and mouse) (?:unchanged|where it is|alone)|(?:don't|do not) change (?:the |my )?(audio|sound|video|input|keyboard and mouse))$/i.exec(part)
  if (keep) {
    const word = (keep[1] || keep[2]).toLowerCase()
    return { medium: word === 'video' ? 'video' : /^(audio|sound)$/.test(word) ? 'audio' : 'hid', keep: true } as const
  }
  const input = /^(?:send|route|move) (?:the )?input from (.+?) to (.+)$/i.exec(part)
  if (input) return { medium: 'hid', from: input[1], to: input[2] } as const
  const audio = /^(?:(?:play|put|send|route|move) )?(?:the )?(?:audio|sound) from (.+?) (?:through|to|on) (.+)$/i.exec(part)
    ?? /^(.+?) (?:audio|sound) (?:through|to|on) (.+)$/i.exec(part)
  if (audio) return { medium: 'audio', from: audio[1], to: audio[2] } as const
  const shared = /^(?:audio|sound) (?:through|to|on) (.+)$/i.exec(part)
  if (shared) return { medium: 'audio', from: null, to: shared[1] } as const
  const room = /^(?:put|show me|show|display) (.+?) in (.+)$/i.exec(part)
  if (room && !/ on /i.test(part)) return { medium: 'video', from: room[1], to: room[2], roomOnly: true } as const
  const video = /^(?:(?:send|route|move|put|show) )?(?:the )?(?:video|picture) from (.+?) (?:to|on) (.+)$/i.exec(part)
    ?? /^(?:(?:put|show me|show|display) )?(.+?) on (.+)$/i.exec(part)
  if (video) return { medium: 'video', from: video[1], to: video[2] } as const
  return null
}

function streamDelta(graph: Substrate, text: string, devices: Device[], catalog: Catalog, context: RequestContext, back = false, draft: Draft = { text }): GraphPreview {
  const { base, answers, subject, target } = draft
  const fail = (reason: string): GraphPreview => ({ source: 'local-rule-based', intentName: null, matchedTarget: null, summary: `${reason} No route is suggested.`, signals: [] })
  if (/\bboth\b/i.test(text)) return fail('Which single destination should receive the stream? Multiple outputs are not supported yet.')
  if (/\b(?:keep|leave) (?:the )?(?:audio|sound|video|input) on\b/i.test(text)) return fail('I cannot verify the current destination. Should I leave the stream unchanged or route it to a named device?')
  const parts = !text && base ? [] : text.split(/\s*,\s*(?:and )?| (?:and (?!mouse\b)|while |but |with (?=(?:audio|sound) ))/i)
  if (parts.length > 5 || graph.load_seed_manifest(streamSeed).productions !== media.length) return fail('Use up to five instructions.')
  const streams: StreamProposal[] = [...(base?.streams ?? [])]
  const preserve: Medium[] = [...(base?.preserve ?? [])]
  const claimed = new Set<Medium>(preserve)
  const nodes = new Map<string, bigint>()
  const signals = ['Ocelot stream grammar']
  const contextual = contextGraph(graph, devices, node, context)
  const bind = endpointResolver(graph, devices, node, context)
  function ask(slot: string, choices: Device[], prompt: string): GraphPreview {
    if (back || parts.some(p => parseStream(p)?.medium === 'hid') || !choices.length) return fail(prompt)
    return { ...fail(prompt), question: { slot, choices, draft, snapshot: bindingSnapshot(devices, context) } }
  }
  const compatible = (medium: Medium, direction: string) => devices.filter(d => d.name && d.id && devices.filter(other => other.id === d.id).length === 1 && portCount(d, medium, direction) === 1)
  const selected = (id: string) => ({ device: devices.find(d => d.id === id)!, role: 'answer' as const })
  function node(d: Device) {
    const known = nodes.get(d.id)
    if (known !== undefined) return known
    const attrs: Record<string, boolean | string> = { device: d.id }
    for (const m of media) {
      for (const side of ['source', 'destination']) {
        attrs[`${m}_${side}`] = portCount(d, m, side === 'source' ? 'source' : 'sink') === 1
      }
    }
    const id = graph.add_node('Device', JSON.stringify(attrs))
    nodes.set(d.id, id)
    return id
  }
  for (const [i, retained] of streams.entries()) {
    const { medium, source, destination, intent } = retained
    if (medium === 'hid' || profiles[medium] !== intent) return fail('Review the original request again.')
    const proposal = planStream(devices, catalog, medium, source, destination, retained.evidence, retained.explanation)
    if (!proposal) return fail('The retained connection is unavailable.')
    streams[i] = proposal
    try { graph.add_edge(node(proposal.source), medium, node(proposal.destination)) }
    catch { return fail('The retained connection is unavailable.') }
    claimed.add(medium)
  }
  for (const [index, part] of parts.entries()) {
    const change = parseStream(part)
    if (!change) return fail('Which source and destination do you mean? Try “Put Laptop on Living Room TV”.')
    const { medium } = change
    const word = medium === 'hid' ? 'input' : medium
    if (claimed.has(medium) && (medium !== 'video' || change.keep || preserve.includes(medium))) return fail('The request gives conflicting instructions for one stream.')
    claimed.add(medium)
    if (change.keep) { preserve.push(medium); continue }
    const fromSlot = `${index}:from`, toSlot = `${index}:to`
    const videos = streams.filter(s => s.medium === 'video')
    const sourceOptions: Device[] = []
    const from = medium === 'hid' ? bind(change.from ?? '', medium, false)
      : answers?.[fromSlot] ? selected(answers[fromSlot])
      : subject && (!change.from || /^(it|that|this)$/i.test(change.from)) ? { device: subject, role: 'retained' as const }
      : change.from === null ? videos.length > 1 ? null : contextual('sharedAudio', videos[0]?.source)
      : /^(it|that|this)$/i.test(change.from) ? contextual(back ? 'back' : medium)
      : /^(here|this computer)$/i.test(change.from) ? contextual('here') : bind(change.from, medium, false, false, sourceOptions)
    const choices: Device[] = []
    const to = medium === 'hid' ? bind(change.to, medium, true)
      : answers?.[toSlot] ? selected(answers[toSlot])
      : target ? { device: target, role: 'retained' as const }
      : 'roomOnly' in change ? bind(change.to, medium, true, true, choices)
      : /^(here|this screen|this computer)$/i.test(change.to) ? contextual('here')
      : /^there$/i.test(change.to) ? contextual('there')
      : bind(change.to, medium, true, false, choices)
    if (!from) {
      const available = compatible(medium, 'source')
      const options = change.from === null && videos.length > 1 ? available.filter(d => videos.some(v => v.source.id === d.id))
        : !change.from || /^(it|that|this)$/i.test(change.from) ? available : available.filter(d => sourceOptions.includes(d))
      return ask(fromSlot, options, `Which device should provide the ${word}? Use its full name.`)
    }
    if (!to && medium !== 'hid') {
      const available = compatible(medium, 'sink').filter(d => d.id !== from.device.id)
      const options = /^(?:the )?(?:screen|display|monitor|speakers?|here|there)$/i.test(change.to) && !choices.length ? available : available.filter(d => choices.includes(d))
      return ask(toSlot, options, 'roomOnly' in change ? `Which display in ${change.to} should show ${from.device.name}?` : `Where should the ${word} from ${from.device.name} go? Use the full destination name.`)
    }
    if (!to) return fail(`Where should the ${word} from ${from.device.name} go? Use the full destination name.`)
    const source = from.device, destination = to.device
    if (medium === 'video' && videos.some(v => v.source.id === source.id || v.destination.id === destination.id)) return fail('Each computer and display may appear only once in a video proposal.')
    if (source.id === destination.id) return fail('Name two distinct endpoints for every stream.')
    const proposal = planStream(devices, catalog, medium, source, destination, { source: from.role, destination: to.role },
      `${describeBinding(from.role, source.name)} → ${describeBinding(to.role, destination.name)}`)
    if (!proposal) return fail(`Each ${word} stream needs one matching source port and one matching sink port and a required routing profile.`)
    try { graph.add_edge(node(proposal.source), medium, node(proposal.destination)) }
    catch { return fail(`Each ${word} stream needs one matching source port and one matching sink port.`) }
    streams.push(proposal)
  }
  if (!streams.length && !(base && preserve.length)) return fail('No stream change requested.')
  const addedVideos = streams.slice(base?.streams.length ?? 0).filter(s => s.medium === 'video')
  const focusId = addedVideos.length === 1 ? addedVideos[0].source.id : base?.focusId
  return { source: 'local-rule-based', intentName: null, matchedTarget: null, delta: { streams, preserve, focusId }, signals, summary: 'Requested stream changes · nothing has been applied.' }
}

// A reply edits only the explicitly reviewed turn. Never reparse a device name
// as an instruction, or carry an input proposal across conversational turns.
export async function replyToPreview(turn: Pick<GraphPreview, 'question' | 'delta'>, reply: string | { id: string },
  catalog: Catalog, devices: Device[], context: RequestContext): Promise<GraphPreview> {
  const reject = (summary: string): GraphPreview => ({ source: 'local-rule-based', signals: [], intentName: null, matchedTarget: null, summary })
  const text = typeof reply === 'string' ? reply.trim().toLowerCase().replace(/[.!?]$/, '').replace(/\s+/g, ' ') : ''
  if (/^(?:neither|none of them|cancel|never mind)$/.test(text)) return { ...reject('Preview discarded. No route is suggested.'), discarded: true }
  const current = (d: Device) => {
    const found = devices.filter(item => item.id === d.id)
    return found.length === 1 && found[0].name === d.name ? found[0] : undefined
  }
  const api = await prepareGraphPreview()
  const graph = new api.WasmSubstrate()
  try {
    const q = turn.question
    if (q) {
      const direction = /^(?:the )?(left|right)(?: one| screen| monitor| display)?$/.exec(text)?.[1]
      const matches = q.choices.filter(d => typeof reply === 'object' ? d.id === reply.id
        : direction ? d.name?.toLowerCase().split(/\s+/).includes(direction) : d.name?.trim().toLowerCase() === text)
      if (matches.length !== 1 || !current(matches[0])) return reject('Choose one of the listed devices.')
      if (q.snapshot !== bindingSnapshot(devices, context)) return reject('The request context changed. Review the original request again.')
      return streamDelta(graph, q.draft.text, devices, catalog, context, false, {
        ...q.draft, answers: { ...q.draft.answers, [q.slot]: matches[0].id },
      })
    }
    const delta = turn.delta
    if (!delta || delta.streams.some(s => s.medium === 'hid')) return reject('Start a new media request.')
    const streams: StreamProposal[] = []
    for (const edge of delta.streams) {
      const source = current(edge.source), destination = current(edge.destination)
      if (!source || !destination) return reject('The endpoints changed. Review the original request again.')
      streams.push({ ...edge, source, destination })
    }
    const edit = planEdit(text, { ...delta, streams })
    if (!edit || /[,;]|\b(?:and|while|but|with|input|keyboard|mouse)\b/.test(edit.clause)) return reject('Specify one media edit and name the connection to change.')
    if (!edit.clause && !edit.base.streams.length && !edit.base.preserve.length) return { ...reject('All proposed connections removed. Nothing has been applied.'), delta: edit.base }
    return streamDelta(graph, edit.clause, devices, catalog, context, false, { ...edit, text: edit.clause })
  } finally { graph.free() }
}
const seed = JSON.stringify({
  id: 'ozma-preview', version: '1.0.0',
  productions: operations.map(op => ({
    src: { type: 'Clause', var: 'source' }, edge_type: 'suggests', tgt: { type: op, var: 'target' },
    where: { type: 'And', items: ['available', 'streamsMatch', ...(requiresInput(op) ? ['explicitInput', 'hidSink'] : ['videoSource'])].map(key => ({
      type: 'Eq', a: { type: 'Attr', node: { type: 'Var', name: 'source' }, key }, b: { type: 'Lit', value: true },
    })) },
    weight: { type: 'Lit', value: 1 }, provenance: 'ozma:preview-v1',
  })),
})

function matchClause(clause: string, devices: Device[]) {
  const matches = devices.flatMap(device => {
    const name = device.name?.trim()
    if (!name || name.length < 2) return []
    const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
    return Array.from(clause.matchAll(new RegExp(`(?<![\\p{L}\\p{N}_])${escaped}(?![\\p{L}\\p{N}_])`, 'giu')), match => ({ device, match }))
  })
  if (matches.length !== 1 || matches[0].device.type !== 'node' || !matches[0].device.id) return null
  const { device, match } = matches[0]
  const phrase = (clause.slice(0, match.index) + '@' + clause.slice(match.index! + match[0].length)).toLowerCase().replace(/^please /, '')
  return { device, phrase }
}

function lexical(phrase: string): Operation | undefined {
  if (/^(?:watch|watching|monitor|monitoring|observe|view) @(?: read only| without (?:controlling it|input))?$/.test(phrase)) return 'observe'
  if (/^(?:show (?:a )?thumbnail of|preview|give me a quick preview of) @$/.test(phrase)) return 'preview'
  if (/^(?:control|controlling|(?:send|use|move) (?:my |the )?(?:keyboard|mouse|keyboard and mouse) (?:to|on)) @$/.test(phrase)) return 'control'
  if (/^(?:open (?:an? )?interactive (?:remote )?desktop on|work interactively on) @$/.test(phrase)) return 'desktop'
}

// No partial results: a missing binding, unavailable capability or runtime failure
// discards the entire scratch graph. No production graph or session API is involved.
export async function graphPreview(text: string, catalog: Catalog, devices: Device[], compact: CompactPreview | null, context: RequestContext = {}): Promise<GraphPreview | null> {
  let wording = text.trim().replaceAll('’', "'").replace(/\s+/g, ' ').replace(/[.!?]$/, '')
    .replace(/^(?:(?:can|could|would) you |i'd like |i want )?(?:please )?/i, '').replace(/ please$/i, '')
  const back = /^(?:switch back|go back|show the previous computer)(?: here)?$/i.test(wording)
  if (back) {
    if (!context.previousId || !context.originId) return {
      source: 'local-rule-based', intentName: null, matchedTarget: null, signals: [],
      summary: !context.previousId ? 'No previous picture is available in this tab. Name the computer and display. No route is suggested.' : 'Where should the previous picture appear? Set “Here” in this tab. No route is suggested.',
    }
    wording = 'put it on here'
  }
  if (/^(?:put|show|display) /i.test(wording)) {
    wording = wording.replace(/(?<! on) (here|there)(?=$| with (?:audio|sound) )/i, ' on $1')
  }
  if (/^same here$/i.test(wording) && context.prior) wording = 'put it on here'
  if (/^(?:no,? )?the other (screen|display|monitor)$/i.test(wording) && context.prior) wording = 'put it on the other screen'
  if (/^no,? (?:use )?.+ instead$/i.test(wording) && context.prior) {
    wording = 'put it on ' + wording.replace(/^no,? (?:use )?/i, '').replace(/ instead$/i, '')
  }
  const shortDisplay = devices.some(d => d.name && wording.toLowerCase().startsWith(`${d.name.trim().toLowerCase()} on `))
  if (/^(?:switch back|same here|use .+ instead|no,? the other .+)$/i.test(wording)) {
    return { source: 'local-rule-based', intentName: null, matchedTarget: null, signals: [], summary: 'Which source and destination should I use? I cannot infer them from a previous request. No route is suggested.' }
  }
  if (shortDisplay || /\b(?:audio|sound|video|picture|input) (?:from|to|through|on)\b|\b(?:keep|leave) (?:the )?(?:audio|video|input)\b|\b(?:put|show|display) .+ (?:on|in) |\bboth\b|^switch .+ to /i.test(wording)) {
    const api = await prepareGraphPreview()
    const graph = new api.WasmSubstrate()
    try { return streamDelta(graph, wording, devices, catalog, context, back) } finally { graph.free() }
  }
  const parts = text.trim().replace(/[.!?]$/, '').split(/\s+while\s+|\s+and\s+(?=(?:watch|monitor|observe|view|control|preview|send|use|move|show|open|work|give)\b)/i)
  if (parts.length === 1 && !/\b(while|then|and|or|but)\b/i.test(text.replace(/keyboard and mouse/gi,'keyboard'))) {
    if (!/[,;]/.test(text) || !/\b(control|watch|monitor|show|keyboard|mouse|input|desktop|preview|view|send|route|move)\b/i.test(text)) return null
  }
  const reject = (why: string): GraphPreview => ({ source: 'local-rule-based', intentName: null, matchedTarget: null,
    summary: `${why} No route is suggested.`, signals: [] })
  if (parts.length < 2 || parts.length > 4 || /[,;@\n]|\b(never|not|no|don't|then|or|but|instead|keep|leave)\b/i.test(text)) {
    return reject('Use two to four separate requests joined by “and” or “while”.')
  }
  const proposals: NonNullable<GraphPreview['proposals']> = []
  let graph: Substrate | undefined
  let usedModel = false
  try {
    const api = await prepareGraphPreview()
    graph = new api.WasmSubstrate()
    if (graph.load_seed_manifest(seed).productions !== operations.length) return reject('The routing grammar is unavailable.')
    for (const part of parts) {
      const binding = matchClause(part, devices)
      if (!binding || proposals.some(p => p.device.id === binding.device.id)) return reject('Each request needs a distinct, unambiguous computer name.')
      const { device, phrase } = binding
      let intent = lexical(phrase)
      // Classifier may refine view-only wording; input always needs a positive lexical match.
      if (!intent && compact && /^(?:let me glance at|take a look at|quick peek at|let me watch) @$/.test(phrase)) {
        const guess = await compact.preview(part, catalog, devices)
        usedModel = true
        if (guess.matchedTarget?.id === device.id && (guess.intentName === 'observe' || guess.intentName === 'preview')) intent = guess.intentName
      }
      if (!intent) return reject('One operation is unclear or unsupported.')
      const profile = catalog[intent]
      const streams = profile?.streams ?? []
      const has = (media: string, direction: string) => portCount(device, media, direction) > 0
      const videoSource = has('video', 'source')
      const hidSink = has('hid', 'sink')
      const streamsMatch = streams.some(s => s.media_type === 'hid') === requiresInput(intent)
        && streams.some(s => s.media_type === 'video') === (intent !== 'control')
        && streams.every(s => s.media_type === 'hid' || s.media_type === 'video' || (s.media_type === 'audio' && (!s.required || has('audio', 'source'))))
        && (intent !== 'desktop' || videoSource)
      const src = graph.add_node('Clause', JSON.stringify({ device: device.id, available: profile?.name === intent,
        streamsMatch, hidSink, videoSource, explicitInput: lexical(phrase) === intent }))
      graph.add_edge(src, 'suggests', graph.add_node(intent, JSON.stringify({ device: device.id })))
      proposals.push({ device, intent })
    }
    return { source: usedModel ? 'local-model' : 'local-rule-based', intentName: null, matchedTarget: null,
      proposals, summary: 'Proposed operations · your current selections are unchanged.', signals: [usedModel ? 'Ocelot + GLiNER compact' : 'Ocelot grammar'] }
  } catch {
    return reject('The local grammar or a required device capability is unavailable.')
  } finally { graph?.free() }
}
