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

export function statusGraph(nodes: readonly { id: string }[], apps: readonly string[]) {
  if (!nodes.length || nodes.length > 8 || new Set(nodes.map(n => n.id)).size !== nodes.length
      || nodes.some(n => !/^node:.+/.test(n.id)) || apps.some(app => !/^[a-z]+$/.test(app))) throw Error('Invalid evidence request')
  const names = [...new Set(apps)].sort()
  const inputs = nodes.map(({ id }) => ({ capability: names.length ? `status.apps:${names.join(',')}` : 'status',
    version: '1', resource: id, output: 'node.status', maxAgeMs: 20000, inputs: [] }))
  return readGraph({ capability: 'collect', version: '1', resource: 'request',
    output: 'status.collection', maxAgeMs: 20000, inputs })
}
