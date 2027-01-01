// Trusted, synchronous transformations only. Planning never invokes adapters.
export type Operation<V extends object> = {
  name: string; inputs: readonly (keyof V)[]; output: keyof V
  effect: 'local' | 'review'; requires: readonly string[]
  run: (...inputs: V[keyof V][]) => V[keyof V] | undefined
}
export type Input<V extends object> = { id: number; type: keyof V; value: V[keyof V] }

export function compose<V extends object>(target: Operation<V>, adapters: Operation<V>[],
  inputs: Input<V>[], grants: ReadonlySet<string>) {
  type Node = { source: Input<V> } | { op: Operation<V>; dependencies: Node[] }
  const allowed = (op: Operation<V>) => op.effect === 'local' && op.requires.every(key => grants.has(key))
  const ambiguous = { detail: 'Which earlier result should this step use? Specify one source or transformation.' }
  const limit = { detail: 'Too many possible transformations. Narrow the request.' }
  if (!allowed(target)) return { detail: 'This step requires permission or review.' }
  if (new Set(inputs.map(i => i.id)).size !== inputs.length) return ambiguous
  // Breadth-first expansion by number of transformations. One binding per
  // semantic type makes shared dependencies explicit and reusable.
  type Plan = { missing: (keyof V)[]; providers: Map<keyof V, Input<V> | Operation<V>> }
  let frontier: Plan[] = [{ missing: [...new Set(target.inputs)], providers: new Map() }]
  let solution: Node | undefined
  for (let depth = 0; depth < 8 && frontier.length; depth++) {
    const next: Plan[] = []
    for (const plan of frontier) {
      const missing = plan.missing.filter(key => !plan.providers.has(key))
      let conflict = false
      for (const key of missing) {
        const sources = inputs.filter(i => i.type === key)
        if (sources.length > 1) conflict = true
        if (sources.length) plan.providers.set(key, sources[0])
      }
      const unresolved = missing.filter(key => !plan.providers.has(key))
      if (unresolved.length) {
        if (depth === 7) continue
        const key = unresolved[0]
        for (const op of adapters) {
          if (op.output !== key || !op.inputs.length || !allowed(op)) continue
          if (next.length >= 64) return limit
          // Sources are bound again after expansion so ambiguity is preserved.
          const providers = new Map([...plan.providers].filter(([, p]) => 'run' in p))
          providers.set(key, op)
          next.push({ providers, missing: [...new Set([...plan.missing, ...op.inputs])] })
        }
        continue
      }
      const memo = new Map<keyof V, Node>(), visiting = new Set<keyof V>()
      function bind(key: keyof V): Node | undefined {
        if (visiting.has(key)) return
        if (memo.has(key)) return memo.get(key)
        const provider = plan.providers.get(key)
        if (!provider) return
        visiting.add(key)
        const node = 'run' in provider ? join(provider) : { source: provider }
        visiting.delete(key)
        if (node) memo.set(key, node)
        return node
      }
      function join(op: Operation<V>): Node | undefined {
        const dependencies = op.inputs.map(bind)
        if (dependencies.every(d => d !== undefined)) return { op, dependencies }
      }
      const root = join(target)
      if (!root) continue
      if (conflict || solution) return ambiguous
      solution = root
    }
    if (solution) break
    frontier = next
  }
  if (!solution) return { detail: 'No compatible earlier result. Specify the input first.' }
  const cache = new Map<Node, V[keyof V]>(), operations: string[] = [], sources = new Set<number>()
  function evaluate(node: Node): V[keyof V] | undefined {
    if ('source' in node) { sources.add(node.source.id); return node.source.value }
    if (cache.has(node)) return cache.get(node)
    const args: V[keyof V][] = []
    for (const dependency of node.dependencies) {
      const value = evaluate(dependency)
      if (value === undefined) return
      args.push(value)
    }
    const value = node.op.run(...args)
    if (value !== undefined) { cache.set(node, value); operations.push(node.op.name) }
    return value
  }
  const value = evaluate(solution)
  if (value === undefined) return { detail: 'This operation cannot use that value.' }
  return { value, type: target.output, source: sources.size === 1 ? [...sources][0] : undefined, sources: [...sources], operations }
}
