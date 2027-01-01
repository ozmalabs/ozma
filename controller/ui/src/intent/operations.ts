// Trusted, synchronous transformations only. Planning never invokes adapters.
export type Operation<V extends object> = {
  name: string; inputs: readonly (keyof V)[]; output: keyof V
  effect: 'local' | 'review'; requires: readonly string[]
  run: (...inputs: V[keyof V][]) => V[keyof V] | undefined
}
export type Input<V extends object> = { id: number; type: keyof V; value: V[keyof V] }

type Node<V extends object> = { source: Input<V> } | { op: Operation<V>; dependencies: Node<V>[] }

// A registry is scoped to a trusted host and one set of capabilities. No user
// text can register handlers or turn a review operation into a local action.
export function registry<V extends object>(adapters: readonly Operation<V>[]) {
  const byOutput = new Map<keyof V, Operation<V>[]>()
  for (const adapter of adapters) {
    const group = byOutput.get(adapter.output) ?? []
    group.push(adapter)
    byOutput.set(adapter.output, group)
  }
  return { providers: (key: keyof V): readonly Operation<V>[] => byOutput.get(key) ?? [] }
}

export function resolvePlan<V extends object>(target: Operation<V>, catalog: ReturnType<typeof registry<V>>,
  inputs: Input<V>[], grants: ReadonlySet<string>) {
  const allowed = (op: Operation<V>) => op.effect === 'local' && op.requires.every(key => grants.has(key))
  const ambiguous = { detail: 'Which earlier result should this step use? Specify one source or transformation.' }
  const limit = { detail: 'Too many possible transformations. Narrow the request.' }
  if (!allowed(target)) return { detail: 'This step requires permission or review.' }
  if (new Set(inputs.map(i => i.id)).size !== inputs.length) return ambiguous
  // Breadth-first expansion by number of transformations. One binding per
  // semantic type makes shared dependencies explicit and reusable.
  type Plan = { missing: (keyof V)[]; providers: Map<keyof V, Input<V> | Operation<V>> }
  let frontier: Plan[] = [{ missing: [...new Set(target.inputs)], providers: new Map() }]
  let solution: Node<V> | undefined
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
        for (const op of catalog.providers(key)) {
          if (!op.inputs.length || !allowed(op)) continue
          if (next.length >= 64) return limit
          // Sources are bound again after expansion so ambiguity is preserved.
          const providers = new Map([...plan.providers].filter(([, p]) => 'run' in p))
          providers.set(key, op)
          next.push({ providers, missing: [...new Set([...plan.missing, ...op.inputs])] })
        }
        continue
      }
      const memo = new Map<keyof V, Node<V>>(), visiting = new Set<keyof V>()
      function bind(key: keyof V): Node<V> | undefined {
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
      function join(op: Operation<V>): Node<V> | undefined {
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
  return { root: solution }
}

export function compose<V extends object>(target: Operation<V>, adapters: Operation<V>[],
  inputs: Input<V>[], grants: ReadonlySet<string>) {
  const plan = resolvePlan(target, registry(adapters), inputs, grants)
  if ('detail' in plan) return plan
  const cache = new Map<Node<V>, V[keyof V]>(), operations: string[] = [], sources = new Set<number>()
  function evaluate(node: Node<V>): V[keyof V] | undefined {
    if ('source' in node) { sources.add(node.source.id); return node.source.value }
    if (cache.has(node)) return cache.get(node)
    const args: V[keyof V][] = []
    for (const dependency of node.dependencies) {
      const value = evaluate(dependency)
      if (value === undefined) return
      args.push(value)
    }
    if (node.op.effect !== 'local' || !node.op.requires.every(key => grants.has(key))) return
    const value = node.op.run(...args)
    if (value !== undefined) { cache.set(node, value); operations.push(node.op.name) }
    return value
  }
  const value = evaluate(plan.root)
  if (value === undefined) return { detail: 'This operation cannot use that value.' }
  return { value, type: target.output, source: sources.size === 1 ? [...sources][0] : undefined, sources: [...sources], operations }
}
