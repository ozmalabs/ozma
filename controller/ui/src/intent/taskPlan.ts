import type { TaskClassification } from './taskClassifier'
import type { Endpoint } from './contextGraph'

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
}

// Only answer exact, side-effect-free requests. Free-form expressions are never evaluated.
function arithmetic(text: string) {
  const match = /^(?:(?:calculate|compute|what is) )?(-?\d{1,7})\s*([+*/×÷-])\s*(-?\d{1,7})$/.exec(text)
  if (!match) return
  const a = Number(match[1]), b = Number(match[3])
  switch (match[2]) {
    case '+': return String(a + b)
    case '-': return String(a - b)
    case '*': case '×': return String(a * b)
    case '/': case '÷': return b === 0 ? 'Division by zero is undefined.' : String(a / b)
  }
}

function inventory(text: string, devices: Endpoint[]) {
  const match = /^(?:list|show|which|what|how many) (?:the )?(?:available |known |configured )?(devices|computers|displays|screens|audio outputs)(?: are (?:available|configured|known))?$/.exec(text)
  if (!match || !devices.length) return
  const found = devices.filter(d => {
    if (match[1] === 'devices') return true
    if (match[1] === 'computers') return d.type === 'node'
    const medium = match[1] === 'audio outputs' ? 'audio' : 'video'
    return d.ports?.some(p => p.direction === 'sink' && p.media_type === medium)
  })
  const names = found.slice(0, 10).map(d => d.name || d.id)
  const label = found.length === 1 ? match[1].slice(0, -1) : match[1]
  return `Loaded inventory: ${found.length} ${label}${names.length ? ` — ${names.join(', ')}` : ''}${found.length > 10 ? '…' : ''}. Live availability unverified.`
}

export function planTasks(task: TaskClassification, devices: Endpoint[]): Step[] {
  let prerequisites: number[] = []
  let group: number[] = []
  const steps: Step[] = []
  task.parts.forEach((part, index) => {
    const id = index + 1
    const capability = capabilities[part.kind]
    const text = part.text.toLowerCase().replace(/[?.!]$/, '').replace(/^please /, '').replace('−', '-')
    if (index && part.link === 'then') {
      prerequisites = group
      group = []
    }
    const dependsOn = [...prerequisites]
    if (index && (part.link === 'condition' || /\b(its|their|that result|the result|if necessary|if needed)\b/.test(text)) && !dependsOn.includes(index)) dependsOn.push(index)
    group.push(id)
    const step: Step = { id, dependsOn, capability, detail: '' }
    if (task.truncated) step.detail = 'Split the request to review all steps.'
    else if (task.structure === 'Alternative' || part.link === 'or') step.detail = 'Choose an alternative first.'
    else if (part.condition) step.detail = `Condition unresolved: ${part.condition}`
    else if (task.structure === 'Conditional') step.detail = 'Conditional request · review only.'
    else if (dependsOn.some(n => !steps[n - 1]?.result)) step.detail = 'Waiting for prerequisite steps.'
    else if (capability === 'inventory') {
      step.result = inventory(text, devices)
      step.detail = step.result ?? 'Sign in to check recent node contact. For inventory, try “List displays”.'
    } else if (capability === 'arithmetic') {
      step.result = arithmetic(text)
      step.detail = step.result ? `Result: ${step.result}` : 'Use two integers and one operator (+, −, × or ÷).'
    } else if (capability === 'preview') step.detail = 'Routing preview only.'
    else if (capability === 'clarify') step.detail = 'Clarify this step.'
    else step.detail = 'Outside Setup’s capabilities.'
    steps.push(step)
  })
  return steps
}
