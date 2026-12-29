import type { Endpoint, RequestContext, Substrate } from './contextGraph'
import type { Capabilities } from './endpointMemory'

type Metric = 'cpu_usage' | 'ram_usage' | 'gpu_usage'
type Rule = { kind: 'overload' } | { kind: 'lower'; metric: Metric } | { kind: 'below'; metric: Metric; limit: number }
type NamedCondition = { current: Endpoint; candidate: Endpoint; display: Endpoint; session: boolean; rule: Rule }
type Field = 'bytes' | 'cpu' | 'gpu' | 'latency'
type Filter = { field: Field; limit: number } | { op: 'And' | 'Or'; items: Filter[] } | { capability: 'gpu' } | { capability: 'app'; name: string }
export const goals = { 'video editing': 'bytes', 'gaming': 'latency', 'software development': 'bytes', 'compiling': 'cpu', '3d rendering': 'gpu' } satisfies Record<string, Field>
export type Activity = { name: string; rank: Field; required: string; preferred: string }
type RoomCondition = {
  nodes: Endpoint[]; room: string; display?: Endpoint; filter?: Filter; rank: Field
  goal?: string; prefer?: Filter; latencyOverride?: number
  declarations?: (Capabilities | undefined)[]
}
export const descriptions = { bytes: 'Most remaining memory', cpu: 'Lowest CPU usage', gpu: 'Lowest GPU usage', latency: 'Lowest TCP connection time' }
function format(field: Field, value: number) {
  if (field === 'bytes') return `${value / 1e9} GB remaining`
  if (field === 'latency') return `${value / 100} ms`
  return `${value / 10}% ${field.toUpperCase()}`
}
function describeFilter(filter: Filter): string {
  if ('op' in filter) return `(${filter.items.map(describeFilter).join(filter.op === 'And' ? ' AND ' : ' OR ')})`
  if ('capability' in filter) return filter.capability === 'gpu' ? 'Dedicated GPU (declared)' : `${filter.name} installed (declared or observed)`
  return `${filter.field === 'bytes' ? '≥' : '<'} ${format(filter.field, filter.limit)}`
}
export function describeRoom(condition: RoomCondition) {
  return [condition.goal && `Goal: ${condition.goal} (resource estimate only)`,
    condition.filter && describeFilter(condition.filter),
    condition.prefer && `Prefer ${describeFilter(condition.prefer)}; otherwise rank all eligible computers`,
    descriptions[condition.rank], condition.latencyOverride !== undefined && `Prioritise lowest TCP time over preferences if any eligible node exceeds ${condition.latencyOverride / 100} ms`,
  ].filter(Boolean).join(' · ')
}

const desktopApps = new Set(['blender', 'krita', 'gimp', 'inkscape', 'freecad'])
export function requestedApps(condition: Condition): string[] {
  const names = new Set<string>()
  function collect(f?: Filter) {
    if (!f) return
    if ('op' in f) f.items.forEach(collect)
    else if ('capability' in f && f.capability === 'app' && desktopApps.has(f.name)) names.add(f.name)
  }
  if ('nodes' in condition) { collect(condition.filter); collect(condition.prefer) }
  return [...names].sort()
}

// A group uses one connective. Require explicit parentheses for mixed logic.
function parseFilter(text: string): Filter | undefined {
  const tokens = text.replace(/,\s*(?:and\s+)?/gi, ' and ').split(/(\(|\)|\band\b|\bor\b)/i).map(s => s.trim().toLowerCase()).filter(Boolean)
  let cursor = 0, leaves = 0
  function group(depth: number): Filter | undefined {
    if (depth > 3) return
    const items: Filter[] = []
    let op: 'And' | 'Or' | undefined
    while (true) {
      const token = tokens[cursor++]
      if (!token) return
      if (token === '(') {
        const nested = group(depth + 1)
        if (!nested || tokens[cursor++] !== ')') return
        items.push(nested)
      } else {
        if (++leaves > 8) return
        const memory = /^at least (\d{1,5}(?:\.\d)?)\s*gb (?:of )?free (?:memory|ram)$/.exec(token)
        const load = /^(?:less than|below|under) (\d{1,3}(?:\.\d)?)\s*% (cpu|gpu) (?:usage|load|utili[sz]ation)$/.exec(token)
        const time = /^(?:less than|below|under) (\d{1,5}(?:\.\d{1,2})?)\s*ms (?:network |tcp )?latency$/.exec(token)
        const app = /^([\p{L}\p{N}][\p{L}\p{N} .+_-]{0,63}) installed$/u.exec(token)
        if (app && !/^(?:no|not|without|except)\b/.test(app[1])) items.push({ capability: 'app', name: app[1].trim() })
        else if (/^(?:a )?(?:dedicated|discrete) gpu$/.test(token)) items.push({ capability: 'gpu' })
        else if (memory) items.push({ field: 'bytes', limit: Math.round(Number(memory[1]) * 1e9) })
        else if (load && Number(load[1]) <= 100) items.push({ field: load[2] === 'cpu' ? 'cpu' : 'gpu', limit: Math.round(Number(load[1]) * 10) })
        else if (time) items.push({ field: 'latency', limit: Math.round(Number(time[1]) * 100) })
        else return
      }
      const next = tokens[cursor]
      if (!next || next === ')') break
      const join = next === 'and' ? 'And' : next === 'or' ? 'Or' : undefined
      if (!join || (op && op !== join)) return
      op = join
      cursor++
    }
    return op ? { op, items } : items[0]
  }
  const result = group(0)
  return cursor === tokens.length ? result : undefined
}
export type Condition = NamedCondition | RoomCondition
const metricKey = (word: string): Metric => /^cpu$/i.test(word) ? 'cpu_usage' : /^gpu$/i.test(word) ? 'gpu_usage' : 'ram_usage'
export const metricName = (key: Metric) => key.split('_')[0].toUpperCase()

export function validateActivity(input: Activity): Activity | string {
  if (!input || typeof input.name !== 'string' || ![input.required, input.preferred].every(v => typeof v === 'string' && v.length <= 256)
    || typeof input.rank !== 'string' || !Object.hasOwn(descriptions, input.rank)) return 'Invalid activity settings.'
  const name = input.name.trim().toLowerCase().replace(/\s+/g, ' ')
  if (!/^[\p{L}\p{N}][\p{L}\p{N} +_-]{0,47}$/u.test(name) || /\b(with|prefer|here|prioriti[sz]e)\b/.test(name)) return 'Choose a short activity name without request keywords.'
  if (Object.hasOwn(goals, name)) return 'Choose a different name from the built-in activities.'
  const required = input.required.trim(), preferred = input.preferred.trim()
  if (required && !parseFilter(required)) return 'Check the required filters. Use measurable limits and group mixed AND/OR with parentheses.'
  if (preferred && !parseFilter(preferred)) return 'Check the preferred filters. Try “a dedicated GPU” or “under 10 ms latency”.'
  return { name, rank: input.rank, required, preferred }
}

export function videoCondition(text: string, devices: Endpoint[], context: RequestContext, activities: Activity[] = []): Condition | string | null {
  const wording = text.trim().replace(/\s+/g, ' ').replace(/[.!?]$/, '')
  const room = /^(find|show) (?:me )?(?:an? |the )?(?:available |online )?computer in (?:the )?(.+?) (with|for) (.+?)( here)?$/i.exec(wording)
  if (room) {
    const [, action, name, mode, request, here] = room
    const normalized = (s: string) => s.trim().toLowerCase().replace(/\s+/g, ' ')
    let requirements = request
    let latencyOverride: number | undefined
    const override = /,? (?:but )?prioriti[sz]e (?:responsiveness|latency) if any eligible (?:computer|node) exceeds (\d{1,5}(?:\.\d{1,2})?)\s*ms$/i.exec(requirements)
    if (override) {
      latencyOverride = Math.round(Number(override[1]) * 100)
      requirements = requirements.slice(0, override.index)
    }
    let prefer: Filter | undefined
    const preference = /(?:, |; |\. | and )prefer (.+)$/i.exec(requirements)
    if (preference) {
      prefer = parseFilter(preference[1])
      if (!prefer) return 'Specify a measurable preference, for example “prefer under 10 ms latency”.'
      requirements = requirements.slice(0, preference.index)
    }
    let goal: string | undefined, preset: Activity | undefined
    if (mode.toLowerCase() === 'for') {
      const [activity, ...rest] = requirements.split(/ with |\. It needs /i)
      goal = normalized(activity)
      const matches = activities.filter(a => a.name === goal)
      if (matches.length > 1) return 'Ambiguous activity. Review your activity settings.'
      if (matches.length) {
        const checked = validateActivity(matches[0])
        if (typeof checked === 'string') return checked
        preset = checked
        if (!prefer && preset.preferred) prefer = parseFilter(preset.preferred)
      }
      if ((!preset && !Object.hasOwn(goals, goal)) || rest.length > 1) return `Choose a supported goal: ${Object.keys(goals).join(', ')}. Or create a personal activity.`
      requirements = rest[0] ?? ''
    }
    const ranking = /(?:^|, (?:and )?| and | ranked by )(?:the )?(lowest (?:network |tcp )?latency|lowest (?:cpu|gpu) (?:usage|load)|most free (?:memory|ram))$/i.exec(requirements)
    if (!ranking && !goal) return 'End with lowest latency, lowest CPU or GPU usage, or most free memory.'
    const rank: Field = !ranking ? preset?.rank ?? goals[goal as keyof typeof goals] : /cpu/i.test(ranking[1]) ? 'cpu' : /gpu/i.test(ranking[1]) ? 'gpu' : /memory|ram/i.test(ranking[1]) ? 'bytes' : 'latency'
    const hard = requirements.slice(0, ranking?.index ?? requirements.length)
    let filter = hard ? parseFilter(hard) : undefined
    if (hard && !filter) return 'Check the filters. Group mixed “and” and “or” conditions with parentheses.'
    if (preset?.required) {
      filter = parseFilter(hard ? `(${preset.required}) and (${hard})` : preset.required)
      if (!filter) return 'Combined activity and request filters exceed the grouping or size limit.'
    }
    const nodes = devices.filter(d => {
      if (d.type !== 'node' || !d.name || !/^node:.+/.test(d.id)) return false
      const hint = context.hints?.find(h => h.deviceId === d.id && h.name === d.name)
      const p = d.location?.physical
      const space = hint?.room || (p?.quality === 'user' && p.mobile === false && typeof p.space === 'string' ? p.space : '')
      return normalized(space) === normalized(name)
    })
    if (!nodes.length) return 'No computers have that room assignment. Check Rooms and personal names.'
    if (nodes.length > 8) return 'Choose a room with at most eight computers for a one-time check.'
    if (nodes.some(n => devices.filter(d => d.id === n.id).length !== 1)) return 'Duplicate computer IDs prevent a reliable comparison.'
    const video = !!here || action.toLowerCase() === 'show'
    const displays = devices.filter(d => d.id === context.originId)
    if (video && (!here || displays.length !== 1 || !displays[0].name || displays[0].ports?.filter(p => p.direction === 'sink' && p.media_type === 'video').length !== 1)) return 'Set “Here” to a display and end the video request with “here”.'
    const declarations = nodes.map(node => context.hints?.find(h => h.deviceId === node.id && h.name === node.name)?.capabilities)
    return { nodes, room: name, filter, rank, goal, prefer, latencyOverride, declarations, display: video ? displays[0] : undefined }
  }
  const match = /^if (.+?) is overloaded and (.+?) is (?:online|available),? (?:then )?(?:suggest )?(?:(?:moving|move|switching|switch) my session there|(?:show|showing|put|putting) (.+?) here)$/i.exec(wording)
  const lower = /^(?:between |of )?([^,]+?) (?:and|or) ([^,]+?), (?:show|use) whichever (?:one )?has (?:the )?(?:lower|lowest) (cpu|gpu|ram|memory) (?:usage|load) here$/i.exec(wording)
    ?? /^show (.+?) or (.+?) here,? whichever (?:one )?has (?:the )?(?:lower|lowest) (cpu|gpu|ram|memory) (?:usage|load)$/i.exec(wording)
  const below = /^(?:show|put) (.+?) here (?:only )?if (?:its )?(cpu|gpu|ram|memory) (?:usage|load) is (?:below|under|less than) (\d{1,3}(?:\.\d)?)\s*(?:%|percent)$/i.exec(wording)
  if (!match && !lower && !below) return null
  if (/(?:\b(?:never|except|unless|not|without)\b|;)/i.test(wording)) return null
  function resolve(value: string) {
    const bare = value.toLowerCase().replace(/^(?:my|the) /, '')
    const found = devices.filter(d => d.name && (d.name.toLowerCase() === bare || d.name.toLowerCase() === value.toLowerCase()
      || context.hints?.some(h => h.deviceId === d.id && h.name === d.name && h.alias && h.alias.toLowerCase().replace(/^(?:my|the) /, '') === bare)))
    const node = found[0]
    return found.length === 1 && node.type === 'node' && node.id.startsWith('node:') && node.id.length > 5
      && devices.filter(d => d.id === node.id).length === 1 ? node : undefined
  }
  const pair = match ?? lower
  const current = resolve(pair ? pair[1] : below![1])
  const candidate = pair ? resolve(pair[2]) : current
  if (!current || !candidate || (pair && current === candidate)) return pair ? 'Name two distinct, unambiguous computers.' : 'Name one unambiguous computer.'
  if (match?.[3] && !/^it$/i.test(match[3]) && resolve(match[3]) !== candidate) return 'Name the same alternative computer in the condition and video request.'
  const session = !!match && !match[3]
  if (session && context.pictureId !== current.id) return 'A session change needs a matching live picture in this tab. Only a video preview is supported.'
  const rule: Rule = below ? { kind: 'below', metric: metricKey(below[2]), limit: Number(below[3]) }
    : lower ? { kind: 'lower', metric: metricKey(lower[3]) } : { kind: 'overload' }
  if (rule.kind === 'below' && rule.limit > 100) return 'Use a percentage from 0 to 100.'
  const displays = devices.filter(d => d.id === context.originId)
  const display = displays[0]
  if (displays.length !== 1 || !display.name || !display.ports?.some(p => p.media_type === 'video' && p.direction === 'sink')) return 'Set “Here” to a video display before checking this condition.'
  const sources = lower ? [current, candidate] : [candidate]
  if (sources.some(d => display === d || d.ports?.filter(p => p.media_type === 'video' && p.direction === 'source').length !== 1)) return 'Each candidate needs one video source and a separate display.'
  return { current, candidate, display, session, rule }
}

type Status = { node_id: string; last_seen_age_s: number;
  desktop_apps?: { evidence: string; found: string[] }
  remaining_memory?: { latest_age_s: number; samples: number; median_bytes: number }
  tcp_connect?: { latest_success_age_s: number; current: { successes: number; median_ms: number } }
  node_usage?: Record<string, {
  samples: number; latest_age_s: number; median_pct: number; elevated: boolean; warning_pct: number
}> }
const validAge = (age: number) => Number.isSafeInteger(age) && age >= 0
const thresholds = { cpu_usage: 85, ram_usage: 90, gpu_usage: 90 }
const lit = (value: number | boolean) => ({ type: 'Lit', value })
const attr = (type: string, key: string) => ({ type: 'Attr', key, node: { type: 'Pick', source: { type: 'NodesOfType', node_type: type } } })

// Use only whitelisted numeric observations; prompt text never becomes an IR term.
function reading(status: Status, key: Metric, seconds: number) {
  const s = status.node_usage?.[key]
  if (!s || !validAge(s.latest_age_s) || s.latest_age_s + seconds >= 20 || !Number.isSafeInteger(s.samples) || s.samples < 3
    || !Number.isFinite(s.median_pct) || s.median_pct < 0 || s.median_pct > 100 || !Number.isInteger(s.median_pct * 10)) return
  return { key, median: s.median_pct, age: s.latest_age_s + seconds, threshold: thresholds[key],
    elevated: s.elevated === true && s.warning_pct === thresholds[key] }
}

export function evaluateCondition(graph: Substrate, condition: NamedCondition, current: Status, candidate: Status, elapsed: number) {
  const reject = (message: string) => ({ message, validMs: 0, source: undefined })
  if (current?.node_id !== condition.current.id.slice(5) || candidate?.node_id !== condition.candidate.id.slice(5)
    || !validAge(current.last_seen_age_s) || !validAge(candidate.last_seen_age_s)) return reject('Missing or mismatched node observations.')
  const seconds = Math.ceil(elapsed / 1000)
  const contactAge = Math.max(current.last_seen_age_s, candidate.last_seen_age_s) + seconds
  graph.add_node('Contact', JSON.stringify({ age: contactAge }))
  const online = { type: 'Lt', a: attr('Contact', 'age'), b: lit(60) }
  const test = (term: object) => graph.evaluate(JSON.stringify(term)) === true
  const policy = condition.rule
  if (!test(online)) return reject(policy.kind === 'below' ? 'The node needs recent controller contact.' : 'Both nodes need recent controller contact.')
  if (policy.kind !== 'overload') {
    const first = reading(current, policy.metric, seconds)
    const second = policy.kind === 'lower' ? reading(candidate, policy.metric, seconds) : undefined
    const label = metricName(policy.metric)
    if (!first || (policy.kind === 'lower' && !second)) return reject(`Insufficient fresh ${label} measurements for this check.`)
    const right = policy.kind === 'below' ? policy.limit : second!.median
    graph.add_node('Comparison', JSON.stringify({ left: first.median * 10, right: Math.round(right * 10) }))
    const a = attr('Comparison', 'left'), b = attr('Comparison', 'right')
    const less = test({ type: 'Lt', a, b })
    const message = `${label} one-minute median: ${condition.current.name} ${first.median}%, `
      + (second ? `${condition.candidate.name} ${right}%.` : `requested below ${right}%.`)
    if (!less && !second) return reject(`${message} The threshold was not met.`)
    if (!less && !test({ type: 'Lt', a: b, b: a })) return reject(`${message} No unique lower reading.`)
    return { message, source: less ? condition.current : condition.candidate,
      validMs: 1000 * Math.min(60 - contactAge, 20 - first.age, 20 - (second?.age ?? 0)) }
  }
  const readings = (Object.keys(thresholds) as Metric[]).flatMap(key => reading(current, key, seconds) ?? [])
  if (!readings.length) return reject('Insufficient recent resource measurements. The condition is unknown.')
  graph.add_node('NodeLoad', JSON.stringify(Object.fromEntries(readings.map(r => [r.key, Math.round(r.median * 10)]))))
  const hot = readings.map(r => ({ type: 'And', items: [lit(r.elevated), { type: 'Gte', a: attr('NodeLoad', r.key), b: lit(r.threshold * 10) }] }))
  if (!test({ type: 'Or', items: hot })) return reject('No elevated resource median was verified on the reporting node.')
  const evidence = readings.filter((_, i) => graph.evaluate(JSON.stringify(hot[i])) === true)
  if (!evidence.length) return reject('No matching evidence.')
  const labels = evidence.map(r => `${r.key.split('_')[0].toUpperCase()} ${r.median}% ≥ ${r.threshold}%`)
  return { message: `${condition.current.name} node medians: ${labels.join(', ')}. ${condition.candidate.name} last seen ${candidate.last_seen_age_s}s before the snapshot.`,
    source: condition.candidate, validMs: 1000 * Math.min(60 - contactAge, ...evidence.map(r => 20 - r.age)) }
}

export function evaluateRoom(graph: Substrate, condition: RoomCondition, observations: Status[], elapsed: number) {
  const seconds = Math.ceil(elapsed / 1000)
  const details: string[] = []
  const { filter, prefer, latencyOverride } = condition
  const eligible: { node: Endpoint; values: Record<string, number>; type: string; preferred: boolean }[] = []
  const fields = new Set<Field>([condition.rank])
  const capabilities: Extract<Filter, { capability: string }>[] = []
  function collect(f: Filter) {
    if ('field' in f) fields.add(f.field)
    else if ('op' in f) f.items.forEach(collect)
    else capabilities.push(f)
  }
  if (filter) collect(filter)
  if (prefer) collect(prefer)
  if (latencyOverride !== undefined) fields.add('latency')
  let unknown = false, ttl = 20
  const test = (term: object) => graph.evaluate(JSON.stringify(term)) === true
  const fresh = (age: number) => validAge(age) && age + seconds < 20
  for (const [i, node] of condition.nodes.entries()) {
    const status = observations[i]
    const report = (why: string) => details.push(`${node.name} (${node.id}): ${why}`)
    if (condition.display && (node.id === condition.display.id || node.ports?.filter(p => p.media_type === 'video' && p.direction === 'source').length !== 1)) {
      report('No distinct compatible video source.'); continue
    }
    if (!status || status.node_id !== node.id.slice(5) || !validAge(status.last_seen_age_s)) {
      unknown = true; report('Contact unknown.'); continue
    }
    if (status.last_seen_age_s + seconds >= 60) { report('No recent contact.'); continue }
    ttl = Math.min(ttl, 60 - status.last_seen_age_s - seconds)
    const mem = status.remaining_memory
    const tcp = status.tcp_connect
    const values: Record<string, number> = {}
    const labels: string[] = [], missing: string[] = []
    const type = `RoomNode${i}`
    if (fields.has('bytes')) {
      if (mem && fresh(mem.latest_age_s) && validAge(mem.samples) && mem.samples >= 3 && validAge(mem.median_bytes)) {
        values.bytes = mem.median_bytes
        ttl = Math.min(ttl, 20 - mem.latest_age_s - seconds)
        labels.push(`${mem.median_bytes / 1e9} GB remaining`)
      } else missing.push('memory')
    }
    for (const field of ['cpu', 'gpu'] as const) {
      if (!fields.has(field)) continue
      const usage = reading(status, metricKey(field), seconds)
      if (usage) {
        values[field] = Math.round(usage.median * 10)
        ttl = Math.min(ttl, 20 - usage.age)
        labels.push(format(field, values[field]))
      } else missing.push(field.toUpperCase())
    }
    const latency = tcp?.current?.median_ms
    if (fields.has('latency') && tcp && fresh(tcp.latest_success_age_s) && validAge(tcp.current?.successes) && tcp.current.successes >= 3
      && typeof latency === 'number' && latency >= 0 && Number.isSafeInteger(Math.round(latency * 100))) {
      values.latency = Math.round(latency * 100)
      ttl = Math.min(ttl, 20 - tcp.latest_success_age_s - seconds)
      labels.push(`${latency} ms`)
    } else if (fields.has('latency')) missing.push('TCP timing')
    const declared = condition.declarations?.[i]
    for (const [index, item] of capabilities.entries()) {
      const label = item.capability === 'gpu' ? 'dedicated GPU' : `${item.name} installed`
      const observed = item.capability === 'app' && desktopApps.has(item.name) && seconds < 20
        && status.desktop_apps?.evidence === 'desktop.system_executable' && Array.isArray(status.desktop_apps.found)
        && status.desktop_apps.found.includes(item.name)
      const value = item.capability === 'gpu' ? declared?.dedicatedGpu
        : observed || declared?.apps?.includes(item.name) ? true : undefined
      if (value === undefined) missing.push(`evidence for ${label}`)
      else {
        if (observed) ttl = Math.min(ttl, 20 - seconds)
        values[`capability${index}`] = Number(value)
        labels.push(observed ? `desktop reported ${item.capability === 'app' ? item.name : ''} executable` : `user-declared ${label}: ${value ? 'yes' : 'no'}`)
      }
    }
    graph.add_node(type, JSON.stringify(values))
    // Positive AND/OR expressions are monotone: run with missing predicates
    // false and true to distinguish definite acceptance, rejection and unknown.
    function term(f: Filter, fallback: boolean): object {
      if ('op' in f) return { type: f.op, items: f.items.map(item => term(item, fallback)) }
      if ('capability' in f) {
        const key = `capability${capabilities.indexOf(f)}`
        return values[key] === undefined ? lit(fallback) : { type: 'Eq', a: attr(type, key), b: lit(1) }
      }
      if (values[f.field] === undefined) return lit(fallback)
      return { type: f.field === 'bytes' ? 'Gte' : 'Lt', a: attr(type, f.field), b: lit(f.limit) }
    }
    if (filter && !test(term(filter, true))) { report(`Excluded · ${labels.join(', ')}`); continue }
    if (filter && !test(term(filter, false))) {
      unknown = true; report(`Missing evidence: ${missing.join(', ')}.`); continue
    }
    if (missing.length) labels.push(`unavailable: ${missing.join(', ')}`)
    const preferred = !!prefer && test(term(prefer, false))
    if (prefer) labels.push(preferred ? 'preference met' : test(term(prefer, true)) ? 'preference unknown' : 'preference unmet')
    report(`Eligible · ${labels.join(', ')}`)
    eligible.push({ node, type, values, preferred })
  }
  const reject = (message: string) => ({ message, details, source: undefined, validMs: 0 })
  if (unknown) return reject('Incomplete evidence could change the result. No recommendation.')
  if (!eligible.length) return reject('No computer met all requirements.')
  const prioritiseLatency = latencyOverride !== undefined && eligible.some(e => e.values.latency !== undefined && test({ type: 'Lt', a: lit(latencyOverride), b: attr(e.type, 'latency') }))
  if (latencyOverride !== undefined && eligible.some(e => e.values.latency === undefined)) return reject('Recent TCP timing is required to check the priority rule.')
  const rank = prioritiseLatency ? 'latency' : condition.rank
  const preferred = eligible.filter(e => e.preferred)
  const pool = !prioritiseLatency && preferred.length ? preferred : eligible
  if (pool.some(e => e.values[rank] === undefined)) return reject('Incomplete evidence could change the result. No recommendation.')
  const winner = pool.find(a => pool.every(b => a === b || test({ type: 'Lt',
    a: attr(rank === 'bytes' ? b.type : a.type, rank), b: attr(rank === 'bytes' ? a.type : b.type, rank) })))
  if (!winner) return reject('The best readings are tied. No unique selection.')
  const title = rank === 'latency' ? 'Lowest eligible TCP connection time' : descriptions[rank]
  const reason = prioritiseLatency ? 'Latency priority triggered. ' : !prefer ? '' : preferred.length ? 'Ranked confirmed preference matches. ' : 'No confirmed preference match; ranked all eligible computers. '
  return { source: winner.node, details, message: `${reason}${title}: ${winner.node.name} (${format(rank, winner.values[rank])}).`, validMs: ttl * 1000 }
}
