// Only declarative reads cross this boundary. Local values, functions, queue
// identities and grants are not part of the proposal.
export type ReadNode = {
  capability: string; version: string; resource: string; output: string
  inputs: readonly ReadNode[]; maxAgeMs: number
}
export function readGraph(goal: ReadNode) {
  const steps: Array<Omit<ReadNode, 'inputs'> & { inputs: number[]; effect: 'read' }> = []
  const seen = new Map<ReadNode, number>(), visiting = new Set<ReadNode>()
  function visit(node: ReadNode): number {
    const existing = seen.get(node)
    if (existing !== undefined) return existing
    if (visiting.has(node) || visiting.size + steps.length >= 64) throw Error('Invalid read graph')
    visiting.add(node)
    const inputs = node.inputs.map(visit)
    if (new Set(inputs).size !== inputs.length) throw Error('Duplicate input')
    visiting.delete(node)
    const id = steps.length
    const { capability, version, resource, output, maxAgeMs } = node
    if (![capability, version, resource, output].every(v => typeof v === 'string' && v.length > 0 && v.length <= 256)
      || !Number.isSafeInteger(maxAgeMs) || maxAgeMs < 1 || maxAgeMs > 60000) throw Error('Invalid read contract')
    steps.push({ capability, version, resource, output, maxAgeMs, inputs, effect: 'read' })
    seen.set(node, id)
    return id
  }
  const graph = { schema: 'ozma.intent.read/1', goal: visit(goal), steps }
  if (new TextEncoder().encode(JSON.stringify(graph)).length > 65536) throw Error('Read graph too large')
  return graph
}

type FactDescriptor = { key: string; unit: string; source: string; consent: string; uses: string[]; maxAgeMs: number }
type Provider = {
  capability: string; output: string; resource?: string; resources?: string[]
  input?: string; minInputs?: number; maxInputs?: number; optionalApps?: string[]
  adapter?: string; entity?: string; facts?: FactDescriptor[]; requires?: string[]; completion?: string
}

// Trusted adapters define the semantics their decoders can actually handle.
const statusUnits = new Map<string, [string, string, number]>([
  ['contact', ['seconds', 'controller.contact', 60000]],
  ['cpu', ['percent', 'node.poll.median', 20000]],
  ['gpu', ['percent', 'node.poll.median', 20000]],
  ['ram', ['percent', 'node.poll.median', 20000]],
  ['bytes', ['bytes', 'node.poll.median', 20000]],
  ['latency', ['milliseconds', 'controller.tcp.median', 20000]],
  ['app', ['boolean', 'desktop.system_executable', 20000]],
])

type Demand = Omit<FactDescriptor, 'uses'> & { uses: readonly string[] }
function supplies(op: Provider, demand: Demand) {
  if (!Array.isArray(op.facts)) return false
  const facts = op.facts.filter(f => f?.key === demand.key)
  if (facts.length !== 1) return false
  const fact = facts[0]
  return fact.unit === demand.unit && fact.source === demand.source && fact.consent === demand.consent
    && fact.maxAgeMs === demand.maxAgeMs && Array.isArray(fact.uses) && demand.uses.every(use => fact.uses.includes(use))
}

// The catalogue supplies data only. A provider must also have a compatible
// local adapter. Never interpret an advertised string as a URL or command.
export function readRegistry(value: unknown) {
  const c = value as { schema: string; effect: string; version: string; maxAgeMs: number; operations: Provider[] }
  if (c?.schema !== 'ozma.intent.read/1' || c.effect !== 'read' || c.version !== '1'
    || !Number.isSafeInteger(c.maxAgeMs) || c.maxAgeMs < 1 || c.maxAgeMs > 60000
    || !Array.isArray(c.operations) || c.operations.length > 64) throw Error('Unsupported read catalogue')
  const byOutput = new Map<string, Provider[]>()
  for (const op of c.operations) {
    if (!op || typeof op.capability !== 'string' || typeof op.output !== 'string') throw Error('Invalid read provider')
    const providers = byOutput.get(op.output) ?? []
    providers.push(op)
    byOutput.set(op.output, providers)
  }
  function provider(output: string, capability: string) {
    const matches = byOutput.get(output)?.filter(op => op.capability === capability)
    if (matches?.length !== 1) throw Error('Missing or ambiguous read provider')
    return matches[0]
  }
  function cover(output: string, entity: string, resource: string, demands: Demand[], compatible: (op: Provider) => boolean) {
    if (!demands.length || demands.length > 12) throw Error('Invalid evidence demand')
    // Each provider is considered once. Keep the least-cost cover for each
    // subset and remember ties, independent of catalogue ordering.
    const plans = new Map<number, { reads: Provider[]; tied: boolean }>([[0, { reads: [], tied: false }]])
    for (const op of byOutput.get(output) ?? []) {
      if (op.entity !== entity || op.completion !== 'observation' || !Array.isArray(op.resources)
        || !op.resources.includes(resource) || !compatible(op)) continue
      const mask = demands.reduce((bits, d, i) => supplies(op, d) ? bits | (1 << i) : bits, 0)
      if (!mask) continue
      for (const [bits, prior] of [...plans]) {
        const combined = bits | mask
        if (combined === bits) continue
        const best = plans.get(combined)
        if (!best || best.reads.length > prior.reads.length + 1)
          plans.set(combined, { reads: [...prior.reads, op], tied: prior.tied })
        else if (best.reads.length === prior.reads.length + 1) plans.set(combined, { ...best, tied: true })
      }
    }
    const result = plans.get((1 << demands.length) - 1)
    if (!result || result.tied) throw Error('Missing or ambiguous evidence provider')
    return result.reads
  }
  return { provider, cover, version: c.version, maxAgeMs: c.maxAgeMs }
}

export function statusGraph(nodes: readonly { id: string }[], apps: readonly string[], catalogue: unknown,
  uses: ReadonlyMap<string, ReadonlySet<string>> = new Map()) {
  if (!nodes.length || nodes.length > 8 || new Set(nodes.map(n => n.id)).size !== nodes.length
      || nodes.some(n => !/^node:.+/.test(n.id)) || apps.some(app => !/^[a-z]+$/.test(app))) throw Error('Invalid evidence request')
  const names = [...new Set(apps)].sort()
  const { provider, cover, version, maxAgeMs } = readRegistry(catalogue)
  const goal = provider('status.collection', 'collect')
  if (goal.resource !== 'request' || goal.input !== 'node.status'
    || !Number.isSafeInteger(goal.minInputs) || !Number.isSafeInteger(goal.maxInputs)
    || goal.minInputs! < 1 || nodes.length < goal.minInputs! || nodes.length > goal.maxInputs!)
    throw Error('Unsupported comparison')
  const required = new Map(uses)
  required.set('contact', new Set(['Lt']))
  if (names.length) required.set('app', new Set(['Eq']))
  const demands = [...required].map(([key, ops]) => {
    const contract = statusUnits.get(key)
    if (!contract) throw Error('Unknown observation type')
    const [unit, source, age] = contract
    return { key, unit, source, maxAgeMs: age, uses: [...ops], consent: key === 'app' ? 'explicit-apps' : 'comparison' }
  })
  const age = Math.min(maxAgeMs, 20000)
  const inputs = nodes.map(({ id }) => {
    const reads = cover('node.status', 'node', id, demands, op => {
      if (op.input !== undefined || !Array.isArray(op.requires) || op.requires.length !== 2
        || !op.requires.includes('read') || !op.requires.includes('node.use') || !Array.isArray(op.facts)) return false
      const supportsApps = Array.isArray(op.optionalApps) && names.every(app => op.optionalApps!.includes(app))
      if (op.adapter === 'desktop.v1' && op.capability === 'desktop')
        return !!names.length && supportsApps && op.facts.every(f => f.key === 'app')
      return op.capability === 'status' && op.adapter === 'status.v1'
        && (!names.length || !op.facts.some(f => f.key === 'app') || supportsApps)
    })
    const status = reads.find(op => op.capability === 'status')
    if (!status || reads.length > 2) throw Error('Unsupported provider set')
    const base = { version, resource: id, output: status.output, maxAgeMs: age, inputs: [] }
    if (reads.length === 1) return { ...base, capability: names.length ? `status.apps:${names.join(',')}` : 'status' }
    const join = provider('node.status', 'merge')
    if (join.input !== 'node.status' || join.minInputs !== 2 || join.maxInputs !== 2
      || !reads.some(op => op.capability === 'desktop')) throw Error('Unsupported evidence merge')
    return { ...base, capability: 'merge', inputs: [{ ...base, capability: 'status' },
      { ...base, capability: `desktop.apps:${names.join(',')}` }] }
  })
  return readGraph({ capability: goal.capability, version, resource: goal.resource,
    output: goal.output, maxAgeMs: age, inputs })
}

type Snapshot = { node_id: string; last_seen_age_s?: number; desktop_apps?: { evidence: string; found: string[] } }
export async function collectSnapshots(plan: ReturnType<typeof readGraph>, fetchStatus: (query: URLSearchParams) => Promise<Snapshot>) {
  const cache = new Map<number, Promise<Snapshot>>()
  function read(index: number): Promise<Snapshot> {
    const prior = cache.get(index)
    if (prior) return prior
    const pending = evaluate(index)
    cache.set(index, pending)
    return pending
  }
  async function evaluate(index: number): Promise<Snapshot> {
    const step = plan.steps[index], id = step.resource.slice(5)
    if (step.capability === 'merge') {
      const [status, desktop] = await Promise.all(step.inputs.map(read))
      if (status.node_id !== id || desktop.node_id !== id || status.desktop_apps) throw Error('Conflicting evidence')
      return { ...status, desktop_apps: desktop.desktop_apps }
    }
    const query = new URLSearchParams({ node_id: id })
    const [operation, names] = step.capability.split(':')
    if (operation === 'desktop.apps') query.set('projection', 'apps')
    if (names) query.set('apps', names)
    const snapshot = await fetchStatus(query)
    if (operation === 'desktop.apps' && Object.keys(snapshot).some(k => k !== 'node_id' && k !== 'desktop_apps'))
      throw Error('Unexpected desktop projection')
    if (snapshot.node_id !== id || (snapshot.desktop_apps && (!names || snapshot.desktop_apps.evidence !== 'desktop.system_executable'
      || !Array.isArray(snapshot.desktop_apps.found) || snapshot.desktop_apps.found.some(app => !names.split(',').includes(app)))))
      throw Error('Unexpected evidence')
    return snapshot
  }
  return Promise.all(plan.steps[plan.goal].inputs.map(async index => {
    const snapshot = await read(index)
    if (typeof snapshot.last_seen_age_s !== 'number') throw Error('Missing contact')
    return { ...snapshot, last_seen_age_s: snapshot.last_seen_age_s }
  }))
}
