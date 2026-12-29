import type { EndpointHint } from './endpointMemory'

// Each preview has one Request root. Evidence is scoped to that graph's lifetime.
export type RequestContext = {
  hints?: EndpointHint[]
  originId?: string
  pictureId?: string
  previousId?: string
  chosenVideoId?: string
  prior?: { sourceId: string; displayId: string }
}

export interface Substrate {
  add_node(type: string, attrs?: string): bigint
  load_seed_manifest(json: string): { productions: number }
  add_edge(source: bigint, type: string, target: bigint): void
  evaluate(term: string): unknown
  free(): void
}

const evidence = {
  origin: 'Request origin',
  picture: 'Source from the picture in this tab',
  previous: 'Previously viewed in this tab (video only)',
  selected: 'Video source chosen from controller context',
  priorSource: 'Source from the preview you chose to follow up',
  priorDisplay: 'Display from previous preview',
  sameRequest: 'Audio source from the requested video',
}
const endpointEvidence = {
  conditional: 'Alternative named in condition',
  named: 'Named explicitly', alias: 'Your device alias', room: 'Your room assignment',
  configured: 'Configured graph room', other: 'Other display in the same room',
  answer: 'Selected in clarification', swap: 'Swapped display', retained: 'From the reviewed proposal', direction: 'Direction in display name',
}
type EndpointRole = keyof typeof endpointEvidence
export type BindingEvidence = keyof typeof evidence | EndpointRole
type Evidence = keyof typeof evidence
export function describeBinding(role: BindingEvidence, name?: string) {
  return `${{ ...evidence, ...endpointEvidence }[role]}: ${name}`
}
const roles = Object.keys(evidence) as Evidence[]
const seed = JSON.stringify({
  id: 'ozma-request-context', version: '1.0.0',
  productions: roles.map(role => ({
    src: { type: 'Request', var: 'request' }, edge_type: role, tgt: { type: 'Device', var: 'device' },
    where: null, weight: { type: 'Lit', value: 1 }, provenance: `ozma:context:${role}`,
  })),
})

// Resolve a role by graph traversal. A present but stale role blocks lower-priority
// evidence. Never substitute another device after the selected one disappears.
const root = { type: 'Pick', source: { type: 'NodesOfType', node_type: 'Request' } }
const neighbours = (role: Evidence) => ({ type: 'Neighbours', node: root, edge_type: role })
const lit = (value: string | boolean | number) => ({ type: 'Lit', value })

export type Endpoint = {
  id: string; name?: string; type?: string
  ports?: Array<{ direction?: string; media_type?: string }>
  location?: { physical?: { space?: string; mobile?: boolean; quality?: string } }
}

// Collect candidates without ordering them. Only a singleton neighbour set can
// resolve. Separate reference nodes prevent matches leaking between clauses.
export function endpointResolver(graph: Substrate, devices: Endpoint[], node: (d: Endpoint) => bigint, context: RequestContext) {
  const production = { src: { type: 'Reference', var: 'reference' }, edge_type: 'candidate',
    tgt: { type: 'Device', var: 'device' }, where: null, weight: lit(1), provenance: 'ozma:endpoint' }
  if (graph.load_seed_manifest(JSON.stringify({ id: 'ozma-endpoints', version: '1.0.0', productions: [production] })).productions !== 1) throw Error('Missing endpoint grammar')
  const normalize = (s: string) => s.trim().toLowerCase().replace(/\s+/g, ' ')
  const entries = devices.filter(d => d.id && d.name?.trim()).map(device => {
    const hint = context.hints?.find(h => h.deviceId === device.id && h.name === device.name)
    const physical = device.location?.physical
    const configured = physical?.quality === 'user' && physical.mobile === false && typeof physical.space === 'string' ? physical.space : ''
    return { device, alias: normalize(hint?.alias || ''), room: normalize(hint?.room || configured),
      roomRole: hint?.room ? 'room' as const : 'configured' as const }
  })
  let serial = 0
  return (name: string, medium: 'video' | 'audio' | 'hid', destination: boolean, roomOnly = false, choices?: Endpoint[]) => {
    const literal = normalize(name)
    const bare = literal.replace(/^(?:the|my) /, '')
    if (!bare || /^(?:it|this|that|here|there|them|other|same|this computer|this screen)$/.test(bare)) return null
    const other = /^(?:other|other screen|other display|other monitor)$/.test(bare)
    const anchorId = context.prior?.displayId || context.originId
    const anchor = entries.filter(e => e.device.id === anchorId)
    const index = ++serial
    const ref = graph.add_node('Reference', JSON.stringify({ index }))
    const candidates = new Map<string, { device: Endpoint; role: EndpointRole }>()
    for (const { device, alias, room, roomRole } of entries) {
      const matches = (value: string) => value === literal || value === bare
      const sink = destination && medium !== 'hid' && device.ports?.some(p => p.direction === 'sink' && p.media_type === medium)
      let role: EndpointRole | undefined
      if (roomOnly) {
        if (sink && room && matches(room)) role = roomRole
      } else if (other) {
        if (sink && medium === 'video' && anchor.length === 1 && room && anchor[0].room === room && device.id !== anchorId
          && anchor[0].device.ports?.some(p => p.direction === 'sink' && p.media_type === 'video')) role = 'other'
      } else if (matches(normalize(device.name!))) role = 'named'
      else if (sink && medium === 'video' && /^(left|right)$/.test(bare) && normalize(device.name!).split(' ').includes(bare)) role = 'direction'
      else if (medium !== 'hid' && alias && matches(alias.replace(/^(?:the|my) /, ''))) role = 'alias'
      else if (sink && room && matches(room)) role = roomRole
      if (!role) continue
      if (devices.filter(d => d.id === device.id).length !== 1) return null
      graph.add_edge(ref, 'candidate', node(device))
      candidates.set(device.id, { device, role })
    }
    const source = { type: 'Neighbours', edge_type: 'candidate', node: { type: 'Pick', source: {
      type: 'NodesWhere', node_type: 'Reference', attr_key: 'index', value: lit(index),
    } } }
    const count = graph.evaluate(JSON.stringify({ type: 'Count', source }))
    if (count !== 1) {
      if (choices && count === candidates.size && candidates.size > 1) {
        for (const candidate of candidates.values()) choices.push(candidate.device)
      }
      return null
    }
    const id = graph.evaluate(JSON.stringify({ type: 'Attr', key: 'device', node: { type: 'Pick', source } }))
    return typeof id === 'string' ? candidates.get(id) ?? null : null
  }
}
function selection(choices: Evidence[]) {
  return JSON.stringify(choices.reduceRight<object>((other, role) => ({
    type: 'IfThenElse',
    cond: role === 'sameRequest' ? { type: 'Eq', a: { type: 'Count', source: neighbours(role) }, b: lit(1) }
      : { type: 'Eq', a: { type: 'Attr', node: root, key: role }, b: lit(true) },
    then: { type: 'IfThenElse',
      cond: { type: 'Eq', a: { type: 'Count', source: neighbours(role) }, b: lit(1) },
      then: lit(role), other: lit('') },
    other,
  }), lit('')))
}

const terms = {
  here: selection(['origin']), there: selection(['priorDisplay']), back: selection(['previous']),
  video: selection(['priorSource', 'selected', 'picture']),
  audio: selection(['priorSource', 'picture']),
  sharedAudio: selection(['sameRequest', 'priorSource', 'picture']),
}

export function contextGraph<T extends { id: string; name?: string }>(graph: Substrate, devices: T[],
  node: (d: T) => bigint, context: RequestContext) {
  const ids: Record<Evidence, string | undefined> = {
    origin: context.originId, picture: context.pictureId, previous: context.previousId,
    selected: context.chosenVideoId, priorSource: context.prior?.sourceId,
    priorDisplay: context.prior?.displayId, sameRequest: undefined,
  }
  if (graph.load_seed_manifest(seed).productions !== roles.length) throw Error('Context grammar unavailable')
  const request = graph.add_node('Request', JSON.stringify(Object.fromEntries(roles.map(r => [r, !!ids[r]]))))
  for (const role of roles) {
    if (!ids[role]) continue
    const found = devices.filter(d => d.id === ids[role])
    if (found.length === 1 && found[0].name) graph.add_edge(request, role, node(found[0]))
  }
  return (reference: keyof typeof terms, videoSource?: T) => {
    if (reference === 'sharedAudio' && videoSource) graph.add_edge(request, 'sameRequest', node(videoSource))
    const role = graph.evaluate(terms[reference]) as Evidence
    if (!roles.includes(role)) return null
    const id = graph.evaluate(JSON.stringify({ type: 'Attr', key: 'device', node: { type: 'Pick', source: neighbours(role) } }))
    const device = devices.find(d => d.id === id)
    return device ? { device, role } : null
  }
}
