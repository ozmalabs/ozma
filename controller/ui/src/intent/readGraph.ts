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

type Provider = {
  capability: string; output: string; resource?: string; resources?: string[]
  input?: string; minInputs?: number; maxInputs?: number; optionalApps?: string[]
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
  return { provider, version: c.version, maxAgeMs: c.maxAgeMs }
}

export function statusGraph(nodes: readonly { id: string }[], apps: readonly string[], catalogue: unknown) {
  if (!nodes.length || nodes.length > 8 || new Set(nodes.map(n => n.id)).size !== nodes.length
      || nodes.some(n => !/^node:.+/.test(n.id)) || apps.some(app => !/^[a-z]+$/.test(app))) throw Error('Invalid evidence request')
  const names = [...new Set(apps)].sort()
  const { provider, version, maxAgeMs } = readRegistry(catalogue)
  const goal = provider('status.collection', 'collect')
  const read = provider('node.status', 'status')
  if (goal.resource !== 'request' || goal.input !== read.output || read.input !== undefined
    || !Number.isSafeInteger(goal.minInputs) || !Number.isSafeInteger(goal.maxInputs)
    || goal.minInputs! < 1 || nodes.length < goal.minInputs! || nodes.length > goal.maxInputs!
    || !Array.isArray(read.resources) || !Array.isArray(read.optionalApps)
    || nodes.some(n => !read.resources!.includes(n.id)) || names.some(app => !read.optionalApps!.includes(app)))
    throw Error('Unsupported comparison')
  const age = Math.min(maxAgeMs, 20000)
  const inputs = nodes.map(({ id }) => ({ capability: names.length ? `status.apps:${names.join(',')}` : read.capability,
    version, resource: id, output: read.output, maxAgeMs: age, inputs: [] }))
  return readGraph({ capability: goal.capability, version, resource: goal.resource,
    output: goal.output, maxAgeMs: age, inputs })
}
