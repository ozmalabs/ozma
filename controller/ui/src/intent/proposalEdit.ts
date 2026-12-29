import type { GraphPreview, StreamProposal } from './graphPreview'
import type { Endpoint } from './contextGraph'

type Delta = NonNullable<GraphPreview['delta']>
type Plan = { base: Delta; clause: string; subject?: Endpoint; target?: Endpoint }
type Edit =
  | { kind: 'swap' }
  | { kind: 'remove'; reference: string }
  | { kind: 'retain'; reference: string }
  | { kind: 'move'; reference: string; destination: string }
  | { kind: 'audioSource'; source: string }
  | { kind: 'add' | 'replace' | 'preserve'; clause: string; medium: 'video' | 'audio' }

function parse(text: string): Edit | null {
  const clause = text.replace(/^(?:actually|and|also|instead|no),? /, '')
  const instead = /^use (.+) instead$/.exec(clause)
  if (instead) return { kind: 'move', reference: 'that', destination: instead[1] }
  if (/^(?:swap|switch) (?:the |those |both )?(?:screens|monitors|displays|videos|those|them)$/.test(clause)) return { kind: 'swap' }
  const remove = /^(?:remove|drop|reject|forget) (.+)$/.exec(clause)
  if (remove) return { kind: 'remove', reference: remove[1] }
  const retain = /^keep (?:only )?(.+)$/.exec(clause)
  const move = /^move (.+?) (?:to|onto) (.+)$/.exec(clause)
  if (move) return { kind: 'move', reference: move[1], destination: move[2] }
  const audioSource = /^(?:keep|use) (?:the )?(?:audio|sound) (?:from|on) (.+)$/.exec(clause)
  if (audioSource) return { kind: 'audioSource', source: audioSource[1] }
  if (/^(keep|leave|don't change|do not change) (?:the |my )?(?:audio|sound|video)(?: unchanged| where it is| alone)?$/.test(clause)) {
    return { kind: 'preserve', clause, medium: /\bvideo\b/.test(clause) ? 'video' : 'audio' }
  }
  if (retain) return { kind: 'retain', reference: retain[1] }
  if (/^(?:(?:play|put|send|route|move) )?(?:the )?(?:sound|audio) (?:from|through|to|on) /.test(clause) || /^.+? (?:sound|audio) (?:through|to|on) /.test(clause)) return { kind: 'replace', clause, medium: 'audio' }
  if (/^(?:put|show|display|send video from) /.test(clause)) return { kind: /^(and|also) /.test(text) ? 'add' : 'replace', clause, medium: 'video' }
  return null
}

// Produce a new draft, never mutate an edge or insert inventory names into the parser.
export function planEdit(text: string, delta: Delta): Plan | null {
  const edit = parse(text)
  if (!edit) return null
  const { streams, preserve } = delta
  const videos = streams.filter(s => s.medium === 'video')
  const audio = streams.find(s => s.medium === 'audio')
  const result = (edges: StreamProposal[], clause = ''): Plan => ({ base: { streams: edges, preserve,
    focusId: edit.kind !== 'swap' && edges.some(e => e.medium === 'video' && e.source.id === delta.focusId) ? delta.focusId : undefined }, clause })
  if (edit.kind === 'swap') {
    if (videos.length !== 2) return null
    return result(streams.map(edge => {
      if (edge.medium !== 'video') return edge
      const destination = videos[edge === videos[0] ? 1 : 0].destination
      return { ...edge, destination, evidence: { ...edge.evidence, destination: 'swap' },
        explanation: `Swapped displays: ${edge.source.name} → ${destination.name}` }
    }))
  }
  if (edit.kind === 'audioSource') {
    if (!audio) return null
    return { ...result(videos, `audio from ${edit.source} through there`), target: audio.destination }
  }
  if ('reference' in edit) {
    const ref = edit.reference.replace(/^the /, '')
    const matches = /^(that|it)$/.test(ref) && streams.length === 1 ? streams
      : /^(sound|audio)$/.test(ref) ? streams.filter(s => s.medium === 'audio')
      : /^(other one|other screen|other display)$/.test(ref) && videos.length === 2 ? videos.filter(s => s.source.id !== delta.focusId && !!delta.focusId)
      : /^(that|it|video|picture|screen)$/.test(ref) ? videos
      : videos.filter(s => [s.source, s.destination].some(d => d.name?.toLowerCase() === edit.reference || d.name?.toLowerCase() === ref))
    if (matches.length !== 1) return null
    const edge = matches[0]
    const remaining = streams.filter(s => s !== edge)
    if (edit.kind === 'remove') return result(remaining)
    if (edit.kind === 'retain') return result(streams.filter(s => s.medium !== edge.medium || s === edge))
    return { ...result(remaining, edge.medium === 'audio' ? `audio from it through ${edit.destination}` : `put it on ${edit.destination}`), subject: edge.source }
  }
  const { medium, kind, clause } = edit
  if (medium === 'video' && kind === 'replace' && videos.length > 1) return null
  const remaining = kind === 'add' ? streams : streams.filter(s => s.medium !== medium)
  return { base: { streams: remaining, preserve: preserve.filter(m => m !== medium), focusId: medium === 'audio' ? delta.focusId : undefined },
    clause: kind === 'preserve' ? `keep ${medium} unchanged` : clause,
    subject: medium === 'video' && videos.length === 1 ? videos[0].source : medium === 'audio' && !videos.length ? audio?.source : undefined }
}
