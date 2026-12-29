import type { Endpoint, RequestContext, Substrate } from './contextGraph'
import type { Capabilities } from './endpointMemory'
import { select, type Fact, type Predicate, type Objective } from './selection'

type Metric = 'cpu_usage' | 'ram_usage' | 'gpu_usage'
type Rule = { kind: 'overload' } | { kind: 'lower'; metric: Metric } | { kind: 'below'; metric: Metric; limit: number }
type NamedCondition = { current: Endpoint; candidate: Endpoint; display: Endpoint; session: boolean; rule: Rule }
type Field = 'bytes' | 'cpu' | 'gpu' | 'latency'
type Filter = { field: Field; limit: number } | { op: 'And' | 'Or'; items: Filter[] } | { capability: 'gpu' } | { capability: 'app'; name: string }
export const goals = { 'video editing': 'bytes', 'gaming': 'latency', 'software development': 'bytes', 'compiling': 'cpu', '3d rendering': 'gpu' } satisfies Record<string, Field>
export type Activity = { name: string; rank: Field; required: string; preferred: string }
type RoomCondition = {
  nodes: Endpoint[]; room: string; display?: Endpoint; filter?: Filter; rank?: Field
  customGoal?: boolean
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
  return [condition.goal && `Goal: ${condition.goal} (${condition.customGoal ? 'using only your explicit criteria' : 'resource estimate only'})`,
    condition.filter && describeFilter(condition.filter),
    condition.prefer && `Prefer ${describeFilter(condition.prefer)}; otherwise rank all eligible computers`,
    condition.rank ? descriptions[condition.rank] : 'Select only a unique match', condition.latencyOverride !== undefined && `Prioritise lowest TCP time over preferences if any eligible node exceeds ${condition.latencyOverride / 100} ms`,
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
      if (rest.length > 1 || !/^[\p{L}\p{N}][\p{L}\p{N} +_-]{0,47}$/u.test(goal) || /\b(?:without|except|not|unless|and|or|if|only)\b/.test(goal)) return 'Separate the activity name from its criteria using “with”.'
      requirements = rest[0] ?? ''
    }
    const ranking = /(?:^|, (?:and )?| and | ranked by )(?:the )?(lowest (?:network |tcp )?latency|lowest (?:cpu|gpu) (?:usage|load)|most free (?:memory|ram))$/i.exec(requirements)
    const customGoal = !!goal && !preset && !Object.hasOwn(goals, goal)
    if (customGoal && !requirements && !prefer) return `What should a computer for ${goal} have? Add “with” and your criteria, or define a personal activity.`
    const rank = !ranking ? preset?.rank ?? (goal && !customGoal ? goals[goal as keyof typeof goals] : undefined) : /cpu/i.test(ranking[1]) ? 'cpu' : /gpu/i.test(ranking[1]) ? 'gpu' : /memory|ram/i.test(ranking[1]) ? 'bytes' : 'latency'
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
    return { nodes, room: name, filter, rank, goal, customGoal, prefer, latencyOverride, declarations, display: video ? displays[0] : undefined }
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
    const pool = [{ node: condition.current, sample: first }]
    if (second) pool.push({ node: condition.candidate, sample: second })
    const result = select(graph, second ? { rank: { key: policy.metric, direction: 'min' } }
      : { required: { key: policy.metric, op: 'Lt', value: Math.round(right * 10) } }, pool,
      ({ sample }) => ({ value: Math.round(sample.median * 10), source: label, validMs: 1000 * (20 - sample.age) }))
    const message = `${label} one-minute median: ${condition.current.name} ${first.median}%, `
      + (second ? `${condition.candidate.name} ${right}%.` : `requested below ${right}%.`)
    if (!result.winner) return reject(`${message} ${second ? 'No unique lower reading.' : 'The threshold was not met.'}`)
    return { message, source: result.winner.node, validMs: Math.min(1000 * (60 - contactAge), result.validMs) }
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

type Key = Field | 'dedicated' | `app:${string}`
function predicate(f?: Filter): Predicate<Key> | undefined {
  if (!f) return
  if ('op' in f) return { op: f.op, items: f.items.map(item => predicate(item)!) }
  if ('field' in f) return { key: f.field, op: f.field === 'bytes' ? 'Gte' : 'Lt', value: f.limit }
  return { key: f.capability === 'gpu' ? 'dedicated' : `app:${f.name}`, op: 'Eq', value: 1 }
}
const objective = (key: Field): Objective<Key> => ({ key, direction: key === 'bytes' ? 'max' : 'min' })
function observation(key: Key, status: Status, declared: Capabilities | undefined, seconds: number): Fact | undefined {
  const measured = (value: number, age: number, source: string) => ({ value, source, validMs: (20 - age - seconds) * 1000 })
  if (key === 'cpu' || key === 'gpu') {
    const s = reading(status, metricKey(key), seconds)
    if (s) return measured(Math.round(s.median * 10), s.age - seconds, `${s.median}% ${key.toUpperCase()}`)
  } else if (key === 'bytes') {
    const s = status.remaining_memory
    if (s && validAge(s.latest_age_s) && validAge(s.samples) && s.samples >= 3 && validAge(s.median_bytes))
      return measured(s.median_bytes, s.latest_age_s, format(key, s.median_bytes))
  } else if (key === 'latency') {
    const s = status.tcp_connect, ms = s?.current?.median_ms
    if (s && validAge(s.latest_success_age_s) && validAge(s.current?.successes) && s.current.successes >= 3 && typeof ms === 'number' && ms >= 0)
      return measured(Math.round(ms * 100), s.latest_success_age_s, `${ms} ms`)
  } else if (key === 'dedicated') {
    const gpu = declared?.dedicatedGpu
    if (typeof gpu === 'boolean') return { value: Number(gpu), source: `user-declared dedicated GPU: ${gpu ? 'yes' : 'no'}`, validMs: Infinity }
  } else {
    const name = key.slice(4), apps = status.desktop_apps
    if (seconds < 20 && desktopApps.has(name) && apps?.evidence === 'desktop.system_executable' && Array.isArray(apps.found) && apps.found.includes(name))
      return measured(1, 0, `desktop reported ${name} executable`)
    if (declared?.apps?.includes(name)) return { value: 1, source: `user-declared ${name} installed: yes`, validMs: Infinity }
  }
}

export function evaluateRoom(graph: Substrate, condition: RoomCondition, observations: Status[], elapsed: number) {
  const seconds = Math.ceil(elapsed / 1000), details: string[] = []
  const { display, filter, prefer, latencyOverride } = condition
  let unknown = false, ttl = 20
  const candidates = condition.nodes.flatMap((node, i) => {
    const status = observations[i], label = `${node.name} (${node.id})`
    if (display && (node.id === display.id || node.ports?.filter(p => p.media_type === 'video' && p.direction === 'source').length !== 1)) {
      details.push(`${label}: No distinct compatible video source.`); return []
    }
    if (!status || status.node_id !== node.id.slice(5) || !validAge(status.last_seen_age_s)) {
      unknown = true; details.push(`${label}: Contact unknown.`); return []
    }
    if (status.last_seen_age_s + seconds >= 60) { details.push(`${label}: No recent contact.`); return [] }
    ttl = Math.min(ttl, 60 - status.last_seen_age_s - seconds)
    return [{ node, label, status, declared: condition.declarations?.[i] }]
  })
  const result = select(graph, {
    required: predicate(filter), preferred: predicate(prefer), rank: condition.rank && objective(condition.rank),
    override: latencyOverride === undefined ? undefined : { whenAny: { key: 'latency', op: 'Gte', value: latencyOverride + 1 }, rank: objective('latency') },
  }, candidates, (c, key) => observation(key, c.status, c.declared, seconds))
  for (const row of result.rows) {
    const labels = [...row.facts.values()].map(f => f.source)
    if (row.missing.length) labels.push(`unavailable: ${row.missing.join(', ')}`)
    if (prefer && row.eligible) labels.push(row.preferred === undefined ? 'preference unknown' : row.preferred ? 'preference met' : 'preference unmet')
    details.push(`${row.candidate.label}: ${row.eligible === undefined ? 'Missing evidence' : row.eligible ? 'Eligible' : 'Excluded'} · ${labels.join(', ')}`)
  }
  const reject = (message: string) => ({ message, details, source: undefined, validMs: 0 })
  if (unknown || result.reason === 'unknown') return reject('Incomplete evidence could change the result. No recommendation.')
  if (result.reason === 'none') return reject('No computer met all requirements.')
  if (result.reason === 'priority') return reject('Recent TCP timing is required to check the priority rule.')
  if (result.reason === 'multiple') return reject('Multiple matches. Add a ranking or another requirement.')
  if (!result.winner) return reject('The best readings are tied. No unique selection.')
  const source = result.winner.node, rank = result.rank?.key as Field | undefined
  const reason = result.override ? 'Latency priority triggered. ' : !prefer ? '' : result.matched ? 'Ranked confirmed preference matches. ' : 'No confirmed preference match; ranked all eligible computers. '
  const title = rank === 'latency' ? 'Lowest eligible TCP connection time' : rank ? descriptions[rank] : 'Unique match'
  const value = rank ? ` (${format(rank, result.rows.find(r => r.candidate === result.winner)!.facts.get(rank)!.value)})` : ''
  return { source, details, message: `${reason}${title}: ${source.name}${value}.`, validMs: Math.min(ttl * 1000, result.validMs) }
}
