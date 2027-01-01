import type { TaskClassification } from './taskClassifier'
import type { Endpoint, RequestContext } from './contextGraph'
import { entities, parseScope } from './entities'
import { compose, type Operation } from './operations'

type Part = TaskClassification['parts'][number]
type Capability = 'inventory' | 'arithmetic' | 'preview' | 'clarify' | 'unavailable'
const capabilities: Record<Part['kind'], Capability> = {
  status: 'inventory', math: 'arithmetic', routing: 'preview', other: 'clarify',
  diagnosis: 'unavailable', automation: 'unavailable', access: 'unavailable', power: 'unavailable',
  recording: 'unavailable', configuration: 'unavailable', files: 'unavailable', apps: 'unavailable',
  planning: 'unavailable', coding: 'unavailable', writing: 'unavailable', help: 'unavailable', information: 'unavailable',
}

type Step = {
  id: number; dependsOn: number[]; capability: Capability; detail: string; result?: string
  operations?: string[]; source?: number
}

type Values = { entities: Endpoint[]; number: number }
type LocalOp = Operation<Values>
const count: LocalOp = { name: 'count', input: 'entities', output: 'number', effect: 'local', requires: [],
  run: input => Array.isArray(input) ? input.length : undefined }
const transforms = [count]

function calculation(operator: string, b: number, a?: number): LocalOp {
  return { name: 'calculate', input: a === undefined ? 'number' : undefined, output: 'number', effect: 'local', requires: [],
    run(input) {
      const left = a ?? input
      if (typeof left !== 'number' || !Number.isSafeInteger(left) || Math.abs(left) > 9999999) return
      switch (operator) {
        case '+': return left + b
        case '-': return left - b
        case '*': case '×': case 'multiply': return left * b
        case '/': case '÷': case 'divide': return b === 0 ? undefined : left / b
      }
    } }
}

// Only answer exact, side-effect-free requests. Free-form expressions are never evaluated.
function arithmetic(text: string) {
  const match = /^(?:(?:calculate|compute|what is) )?(-?\d{1,7})\s*([+*/×÷-])\s*(-?\d{1,7})$/.exec(text)
  if (match) return calculation(match[2], Number(match[3]), Number(match[1]))
  const ref = /^(multiply|divide) (?:it|that|the result|that result|the count) by (-?\d{1,7})$/.exec(text)
  if (ref) return calculation(ref[1], Number(ref[2]))
}

function inventory(text: string, devices: Endpoint[], context: RequestContext) {
  const match = /^(?:list|show|which|what|how many) (?:the )?(?:available |known |configured )?(devices|computers|displays|screens|audio outputs)(?: are (?:available|configured|known))?(?: (in) (?:the )?([\p{L}\p{N} _-]+))?$/u.exec(text)
  if (!match || !devices.length) return
  if (match[3] && /\b(online|offline|connected|active|running|playing|now|currently|using)\b/.test(match[3])) return
  const medium = match[1] === 'audio outputs' ? 'audio' : ['displays', 'screens'].includes(match[1]) ? 'video' : undefined
  const rows = entities(devices, context).query({
    scope: parseScope(match[2], match[3]), type: match[1] === 'computers' ? 'node' : undefined,
    port: medium ? { medium, direction: 'sink' } : undefined,
  })
  if (typeof rows === 'string') return { detail: rows }
  if (match[3] && !rows.length) return { detail: 'No matching devices in the loaded inventory. Check the room assignment.' }
  const found = rows.map(row => row.device)
  const names = found.slice(0, 10).map(d => d.name || d.id)
  const label = found.length === 1 ? match[1].slice(0, -1) : match[1]
  return { found, result: `Loaded inventory: ${found.length} ${label}${names.length ? ` — ${names.join(', ')}` : ''}${found.length > 10 ? '…' : ''}. Live availability unverified.` }
}

export function planTasks(task: TaskClassification, devices: Endpoint[], context: RequestContext = {}): Step[] {
  let prerequisites: number[] = []
  let group: number[] = []
  const steps: Step[] = []
  const outputs: { id: number; type: keyof Values; value: Values[keyof Values] }[] = []
  const grants = new Set(devices.length ? ['loaded-inventory'] : [])
  task.parts.forEach((part, index) => {
    const id = index + 1
    const capability = capabilities[part.kind]
    const text = part.text.toLowerCase().replace(/[?.!]$/, '').replace(/^please /, '').replace('−', '-')
    if (index && part.link === 'then') {
      prerequisites = group
      group = []
    }
    const dependsOn = [...prerequisites]
    const math = capability === 'arithmetic' ? arithmetic(text) : undefined
    const counting = capability === 'inventory' && /^(?:count (?:them|those|the results)|how many are there)$/.test(text)
    const references = (counting || math?.input) && part.link === 'and' ? [...group] : [...prerequisites]
    for (const n of references) if (!dependsOn.includes(n)) dependsOn.push(n)
    if (index && (part.link === 'condition' || /\b(its|their|that result|the result|if necessary|if needed)\b/.test(text)) && !dependsOn.includes(index)) dependsOn.push(index)
    group.push(id)
    const step: Step = { id, dependsOn, capability, detail: '' }
    if (task.truncated) step.detail = 'Split the request to review all steps.'
    else if (task.structure === 'Alternative' || part.link === 'or') step.detail = 'Choose an alternative first.'
    else if (part.condition) step.detail = `Condition unresolved: ${part.condition}`
    else if (task.structure === 'Conditional') step.detail = 'Conditional request · review only.'
    else if (dependsOn.some(n => !steps[n - 1]?.result)) step.detail = 'Waiting for prerequisite steps.'
    else if (capability === 'inventory' || capability === 'arithmetic') {
      const answer = capability === 'inventory' && !counting ? inventory(text, devices, context) : undefined
      const op: LocalOp | undefined = counting ? count : math ?? (answer?.found ? {
        name: 'inventory', output: 'entities', effect: 'local', requires: ['loaded-inventory'], run: () => answer.found,
      } : undefined)
      if (!op) step.detail = answer?.detail ?? (capability === 'inventory' ? 'Sign in to check recent node contact. For inventory, try “List displays”.' : 'Use two integers and one operator (+, −, × or ÷).')
      else {
        const needsCount = !!math && text.includes('the count by')
        const inputs = outputs.filter(o => references.includes(o.id) && (!needsCount || o.type === 'entities' || steps[o.id - 1].operations?.at(-1) === 'count'))
        const outcome = compose<Values>(op, needsCount ? transforms : [], inputs, grants)
        if (outcome.value === undefined || !outcome.type) step.detail = math && /(?:[÷/]|divide .+ by)\s*-?0+$/.test(text) ? 'Division by zero is undefined.' : outcome.detail ?? 'No result.'
        else {
          outputs.push({ id, type: outcome.type, value: outcome.value })
          step.source = outcome.source
          step.operations = outcome.operations
          step.result = answer?.result ?? String(outcome.value)
          const trace = outcome.source ? `Step ${outcome.source} → ${outcome.operations.join(' → ')} · ` : ''
          step.detail = answer?.result ?? `${trace}Result: ${step.result}`
        }
      }
    } else if (capability === 'preview') step.detail = 'Routing preview only.'
    else if (capability === 'clarify') step.detail = 'Clarify this step.'
    else step.detail = 'Outside Setup’s capabilities.'
    steps.push(step)
  })
  return steps
}
