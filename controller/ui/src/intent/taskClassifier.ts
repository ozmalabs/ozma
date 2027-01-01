import { rankTasks } from './localSemanticPreview'

// These categories describe requests. They are never routing intents or grants.
const categories = {
  diagnosis: ['Troubleshooting', 'Describe the affected device and what stopped working.', /\b(troubleshoot|diagnose|debug|find out why|laggy|lagging|stutter\w*|flicker\w*|broken|failed|failing|keeps? disconnecting|no signal|no sound|black screen|not working|won\x27t connect|can\x27t hear)\b/],
  status: ['Status and inventory', 'Check the controller for current devices and activity.', /\b(status|online|offline|connected devices|available (screens|devices|displays)|who is using|what(?:\x27s| is) (?:playing|running|connected|active|on)|which .+ (?:active|available|connected))\b/],
  automation: ['Automation', 'Specify the trigger and the desired change. Setup cannot schedule actions.', /\b(whenever|every (day|night|morning|week|weekday)|automatically|schedule|at \d{1,2}(:\d\d| ?[ap]m)|when(?! (?:is|was|will|did|does)\b)|if|once|until|after|before|remind me)\b/],
  access: ['Access and sharing', 'Review permissions separately. This preview cannot grant access.', /\b(grant|revoke|permission\w*|invite|share (?:my |the )?(?:screen|desktop|access)|give .+ access|allow .+ to|let (?!me\b)\w+ (?:watch|use|control))\b/],
  power: ['Power management', 'Power changes require a separate device action.', /\b(reboot|restart|wake|shutdown|shut down|suspend|hibernate|power (on|off)|turn (?:on|off)|turn .+ (?:on|off))\b/],
  recording: ['Recording and capture', 'Capture and recording are outside this routing preview.', /\b(record|recording|screenshot|take a snapshot|capture (?:the |my )?(?:screen|session|video))\b/],
  configuration: ['Configuration', 'Review device settings separately.', /\b(configure|calibrate|brightness|resolution|refresh rate|volume|mute|unmute|pair|install|update firmware|rename)\b/],
  files: ['Files and transfer', 'File operations are outside this routing preview.', /\b(copy|upload|download|transfer|sync|back up|backup|delete|move files|send (the |my )?(file|folder))\b/],
  apps: ['Application task', 'Open or operate the application on its computer.', /\b(launch|start (?:a |the )?(?:meeting|call|app)|open (?!.*desktop\b)|play (?:music|a song)|watch (?:a movie|a film|netflix|youtube)|join (?:a |the |my )?(?:meeting|call))\b/],
  planning: ['Planning and comparison', 'Describe the desired result as a specific connection to preview it.', /\b(compare|recommend|plan|design|best way|optimi[sz]e|choose between|pros and cons)\b/],
  coding: ['Programming', 'Code generation is outside this routing preview.', /\b(python|javascript|typescript|sql|write (?:a |some )?(?:script|code|function)|programming)\b/],
  writing: ['Writing and language', 'Text generation is outside this routing preview.', /\b(write|draft|rewrite|summari[sz]e|translate|compose|proofread)\b/],
  math: ['Calculation', 'Use a simple calculation with two integers.', /\b(calculate|compute|multiply|divide|solve|percentage)\b|^(?:what is )?-?\d+\s*[+*/×÷−-]\s*-?\d+/],
  help: ['Instructions', 'Ask for a specific connection to see a preview.', /^(?:how (?:can|do|would|should) (?:i|we)|how to|help me|explain|teach me|tell me how|show me how)\b/],
  information: ['Information request', 'This preview cannot answer general questions or verify live state.', /^(?:what|which|when|where|why|who|how|is|are|does|do you|can i|could i|tell me about)\b/],
  routing: ['Routing', 'Name a source, a destination and the stream you want to change.', /\b(watch|view|observe|monitor|preview|glance|peek|control|controlling|keyboard|mouse|interactive\w*|remote desktop|input|audio|sound|video|picture|screen|display|switch back|go back|same here|put .+ (?:on|in|here|there)|show .+ (?:on|in|here|there)|route|switch .+ to)\b/],
  other: ['Unclassified request', 'Try describing the computer, display or audio connection you want.', /$^/],
} as const
type Kind = keyof typeof categories
const examples = {
  diagnosis: ['My display keeps cutting out and the picture freezes', 'I cannot hear anything from my speakers'],
  status: ['Which computers are currently connected and available?'],
  automation: ['Run a task automatically at a scheduled time'],
  access: ['Give a colleague permission to use my computer'],
  power: ['Shut down or restart a computer'],
  configuration: ['Change the screen resolution and refresh rate'],
  files: ['Move documents between computers'],
  planning: ['Compare options and recommend the best setup'],
  coding: ['Create a computer program or fix code'],
  writing: ['Compose a letter or a short story'],
  math: ['Work out a mathematical equation'],
  routing: ['View a computer screen or control a remote desktop', 'Send sound to headphones or video to a display'],
} satisfies Partial<Record<Kind, string[]>>

export type TaskClassification = {
  parts: { text: string; kind: Kind; label: string; method: 'MiniLM' | 'wording' | 'unknown'; link: 'start' | 'and' | 'then' | 'or' | 'condition'; condition?: string }[]
  truncated: boolean
  structure: 'Single task' | 'Multiple tasks' | 'Sequence' | 'Conditional' | 'Alternative'
  reviewOnly: boolean
  summary: string
}

export async function classifyTask(text: string, useMiniLM = true): Promise<TaskClassification> {
  const clean = text.trim().replaceAll('’', "'").replace(/\s+/g, ' ')
  const normalized = clean.toLowerCase().replace(/^(?:(?:can|could|would) you )?(?:please )?/, '')
  const sequence = /\b(?:then|next|afterwards|followed by)\b/.test(normalized)
  const alternative = /\bor\b/.test(normalized)
  const tokens = clean.split(/(\s*(?:;|[.!?]\s+|,?\s+(?:and then|then|next|afterwards|while|and(?! mouse\b| keyboard\b)|or|also|followed by)\s+|,\s+(?=(?:show|send|watch|put|record|restart|open|route|turn|start|copy|give|control|audio|sound|compare|move|calculate|list)\b))\s*)/i)
  const clauses = tokens.flatMap((text, i) => i % 2 || !text ? [] : [{ text, separator: tokens[i - 1] ?? '' }])
  const parts: TaskClassification['parts'] = []
  for (const { text: clause, separator } of clauses.slice(0, 8)) {
    const raw = clause.toLowerCase().replace(/^(?:(?:can|could|would) you )?(?:please )?/, '')
    const guard = / (if|when|unless|until|whenever) (.+)$/.exec(raw)
    const value = guard ? raw.slice(0, guard.index) : raw
    const previous = parts.at(-1)
    const link = !previous ? 'start' : /\b(?:then|next|afterwards|followed by)\b/i.test(separator) ? 'then'
      : /\bor\b/i.test(separator) ? 'or' : /^(?:when|whenever|if|unless|once|after|before) /i.test(previous.text) ? 'condition' : 'and'
    const condition = guard?.[0].trim() ?? (link === 'condition' ? previous?.text : undefined)
    let kind: Kind = /\b(?:latency|jitter|response time|connection health|slow|freezing|lag|(?:cpu|gpu|ram|memory) (?:usage|load|utili[sz]ation|pressure)|high (?:cpu|gpu|ram|memory))\b/.test(value) && !/\bcompare\b/.test(value) ? 'diagnosis'
      : /^(?:count (?:them|those|the results)|how many are there)[?.!]?$/i.test(value) ? 'status'
      : /^(?:list|show|which|what|how many) (?:the )?(?:available |known |configured )?(devices|computers|displays|screens|audio outputs)\b/.test(value) ? 'status'
      : /^(?:move|switch|transfer) (?:my |the )?session to /.test(value) ? 'routing'
      : (Object.keys(categories) as Kind[]).find(key => categories[key][2].test(value)) ?? 'other'
    let method: TaskClassification['parts'][number]['method'] = 'wording'
    if (kind === 'other') {
      method = 'unknown'
      if (useMiniLM && value.split(' ').length >= 3 && clauses.length <= 4) {
        try {
          const [first, second] = await rankTasks(value, examples)
          if (first.score >= 0.48 && first.score - second.score >= 0.06) {
            kind = first.label as Kind
            method = 'MiniLM'
          }
        } catch { /* A missing model leaves the request unclassified. */ }
      }
    }
    parts.push({ text: clause, kind, label: categories[kind][0], method, link, condition })
  }
  const conditional = /\b(whenever|when(?! (?:is|was|will|did|does)\b)|if|unless|once|until|after|before)\b/.test(normalized)
  const structure = conditional ? 'Conditional' : sequence ? 'Sequence' : alternative ? 'Alternative' : clauses.length > 1 ? 'Multiple tasks' : 'Single task'
  const unsupported = parts.find(p => p.kind !== 'routing' && p.kind !== 'other')
  const negative = /\b(?:never|do not|don't|stop|avoid) (?:watch|control|show|send|route|move|open|put|use|switch|display)\b/.test(normalized)
  const reviewOnly = negative || !!unsupported || conditional || sequence || alternative || clauses.length > 8
    || parts.some(p => p.kind === 'routing' && p.method === 'MiniLM')
  const reason = negative ? 'This request excludes or stops an action. State the connection you want to preview.'
    : clauses.length > 8 ? 'Showing the first eight parts. Split this request into smaller tasks.'
    : conditional ? categories.automation[1] : sequence ? 'Ordered steps cannot be applied as simultaneous connections.'
    : alternative ? 'Choose one alternative to preview.' : categories[unsupported?.kind ?? 'other'][1]
  return { parts, structure, reviewOnly, truncated: clauses.length > 8, summary: `${reason} No route is suggested.` }
}
