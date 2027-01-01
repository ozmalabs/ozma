import type { Substrate } from './contextGraph'

// Adapters supply normalized facts. Only generated attribute names reach Ocelot.
export type Fact = { value: number; source: string; validMs: number }
export type Predicate<K extends string> = { key: K; op: 'Lt' | 'Gte' | 'Eq'; value: number }
  | { op: 'And' | 'Or'; items: Predicate<K>[] }
export type Objective<K extends string> = { key: K; direction: 'min' | 'max' }
export type Selection<K extends string> = {
  required?: Predicate<K>; preferred?: Predicate<K>; rank?: Objective<K>
  override?: { whenAny: Predicate<K>; rank: Objective<K> }
}

export function requiredFacts<K extends string>(plan: Selection<K>) {
  const keys = new Map<K, string>()
  const add = (key: K) => { if (!keys.has(key)) keys.set(key, `f${keys.size}`) }
  function visit(p?: Predicate<K>) {
    if (!p) return
    if ('items' in p) p.items.forEach(visit)
    else add(p.key)
  }
  visit(plan.required); visit(plan.preferred); visit(plan.override?.whenAny)
  if (plan.rank) add(plan.rank.key)
  if (plan.override) add(plan.override.rank.key)
  return keys
}

export function select<T, K extends string>(graph: Substrate, plan: Selection<K>, candidates: T[],
  read: (candidate: T, key: K) => Fact | undefined) {
  const keys = requiredFacts(plan)
  const lit = (value: boolean | number) => ({ type: 'Lit', value })
  const attr = (type: string, key: K) => ({ type: 'Attr', key: keys.get(key), node: { type: 'Pick', source: { type: 'NodesOfType', node_type: type } } })
  const test = (term: object) => graph.evaluate(JSON.stringify(term)) === true
  let validMs = Infinity
  const rows = candidates.map((candidate, i) => {
    const type = `Candidate${i}`, facts = new Map<K, Fact>(), missing: K[] = []
    const values: Record<string, number> = {}
    for (const [key, name] of keys) {
      const fact = read(candidate, key)
      if (!fact || !Number.isSafeInteger(fact.value) || !(fact.validMs > 0)) { missing.push(key); continue }
      facts.set(key, fact); values[name] = fact.value; validMs = Math.min(validMs, fact.validMs)
    }
    graph.add_node(type, JSON.stringify(values))
    function term(p: Predicate<K>, fallback: boolean): object {
      if ('items' in p) return { type: p.op, items: p.items.map(child => term(child, fallback)) }
      return facts.has(p.key) ? { type: p.op, a: attr(type, p.key), b: lit(p.value) } : lit(fallback)
    }
    // Positive AND/OR expressions are monotone. Agreement at both extremes is decisive.
    const check = (p?: Predicate<K>) => !p || test(term(p, false)) ? true : test(term(p, true)) ? undefined : false
    return { candidate, type, facts, missing, eligible: check(plan.required), preferred: check(plan.preferred), trigger: check(plan.override?.whenAny) }
  })
  const eligible = rows.filter(r => r.eligible)
  const override = !!plan.override && eligible.some(r => r.trigger)
  const rank = override ? plan.override!.rank : plan.rank
  const matches = !override && plan.preferred ? eligible.filter(r => r.preferred) : []
  const pool = matches.length ? matches : eligible
  const result = (reason: 'unknown' | 'none' | 'priority' | 'tie' | 'multiple' | 'selected', winner?: T) =>
    ({ reason, winner, rows, rank, override, matched: !!matches.length, validMs })
  if (rows.some(r => r.eligible === undefined)) return result('unknown')
  if (!pool.length) return result('none')
  if (plan.override && eligible.some(r => r.trigger === undefined)) return result('priority')
  if (!rank) return pool.length === 1 ? result('selected', pool[0].candidate) : result('multiple')
  if (pool.some(r => !r.facts.has(rank.key))) return result('unknown')
  const winner = pool.find(a => pool.every(b => a === b || test({ type: 'Lt',
    a: attr(rank.direction === 'max' ? b.type : a.type, rank.key), b: attr(rank.direction === 'max' ? a.type : b.type, rank.key) })))
  return winner ? result('selected', winner.candidate) : result('tie')
}
