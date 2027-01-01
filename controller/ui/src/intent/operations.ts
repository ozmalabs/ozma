// Only trusted local adapters can produce operations. An operation describes a
// single transformation; the planner finds a unique shortest chain by type.
export type Operation<V extends object> = {
  name: string; input?: keyof V; output: keyof V
  effect: 'local' | 'review'; requires: readonly string[]
  run: (input: V[keyof V] | undefined) => V[keyof V] | undefined
}

export function compose<V extends object>(target: Operation<V>, adapters: Operation<V>[],
  inputs: { id: number; type: keyof V; value: V[keyof V] }[], grants: ReadonlySet<string>) {
  type Path = { operations: Operation<V>[]; source?: typeof inputs[number] }
  const allowed = (op: Operation<V>) => op.effect === 'local' && op.requires.every(key => grants.has(key))
  if (!allowed(target)) return { detail: 'This step requires permission or review.' }
  let paths: Path[] = [{ operations: [target] }]
  for (let depth = 0; depth < 8 && paths.length; depth++) {
    const matches: Path[] = []
    const next: Path[] = []
    for (const path of paths) {
      const key = path.operations[0].input
      if (key === undefined) { matches.push(path); continue }
      for (const source of inputs) if (source.type === key) matches.push({ ...path, source })
      for (const op of adapters) {
        if (op.output !== key || op.input === undefined || !allowed(op) || path.operations.some(p => p.input === op.input)) continue
        if (next.length >= 64) return { detail: 'Too many possible transformations. Narrow the request.' }
        next.push({ operations: [op, ...path.operations] })
      }
    }
    if (matches.length > 1) return { detail: 'Which earlier result should this step use? Specify one source or transformation.' }
    if (matches.length === 1) {
      const { source, operations } = matches[0]
      let value = source?.value
      for (const op of operations) {
        value = op.run(value)
        if (value === undefined) return { detail: 'This operation cannot use that value.' }
      }
      return { value, type: target.output, source: source?.id, operations: operations.map(op => op.name) }
    }
    paths = next
  }
  return { detail: 'No compatible earlier result. Specify the input first.' }
}
