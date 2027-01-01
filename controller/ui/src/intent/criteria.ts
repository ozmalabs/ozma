import type { Predicate, Objective } from './selection'

// Vocabulary entries come from trusted adapters. User text only supplies values.
export type Criterion<K extends string> = {
  parse: (text: string) => Predicate<K> | undefined
  rank?: { phrase: RegExp; objective: Objective<K> }
}

export function criteria<K extends string>(entries: Criterion<K>[]) {
  function parse(text: string): Predicate<K> | undefined {
    const tokens = text.replace(/,\s*(?:and\s+)?/gi, ' and ').split(/(\(|\)|\band\b|\bor\b)/i).map(s => s.trim().toLowerCase()).filter(Boolean)
    let cursor = 0, leaves = 0
    function group(depth: number): Predicate<K> | undefined {
      if (depth > 3) return
      const items: Predicate<K>[] = []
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
          const matches = entries.map(entry => entry.parse(token)).filter(p => p !== undefined)
          if (matches.length !== 1) return
          items.push(matches[0])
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
  function splitRank(text: string) {
    const matches = entries.flatMap(({ rank }) => {
      if (!rank) return []
      const suffix = new RegExp(`(?:^|, (?:and )?| and | ranked by )(?:the )?(?:${rank.phrase.source})$`, 'i').exec(text)
      return suffix ? [{ text: text.slice(0, suffix.index), rank: rank.objective }] : []
    })
    return matches.length === 1 ? matches[0] : { text, rank: undefined }
  }
  return { parse, splitRank }
}
