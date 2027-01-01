import type { Endpoint, RequestContext } from './contextGraph'

export const normalize = (s: string) => s.trim().toLowerCase().replace(/\s+/g, ' ')
export function portCount(device: Endpoint, medium: string, direction: string) {
  return device.ports?.filter(p => p.media_type === medium && p.direction === direction).length ?? 0
}

export type Scope = { in: string } | { among: string[] } | { sameRoomAs: 'origin' | 'picture' }
export type EntityQuery = { scope?: Scope; type?: string; port?: { medium: string; direction: string } }

// A request-local projection. Group membership never grants permission to use a device.
export function entities(devices: Endpoint[], context: RequestContext) {
  const counts = new Map<string, number>()
  for (const d of devices) counts.set(d.id, (counts.get(d.id) ?? 0) + 1)
  const entries = devices.map(device => {
    const unique = !!device.id && counts.get(device.id) === 1
    const hints = unique && device.name?.trim() ? context.hints?.filter(h => h.deviceId === device.id && h.name === device.name) : undefined
    const hint = hints?.length === 1 ? hints[0] : undefined
    const physical = device.location?.physical
    const configured = physical?.quality === 'user' && physical.mobile === false && typeof physical.space === 'string' ? physical.space : ''
    return { device, unique, alias: normalize(hint?.alias || ''), room: normalize(hint?.room || configured),
      roomRole: hint?.room ? 'room' as const : 'configured' as const, declarations: hint?.capabilities }
  })
  function resolve(text: string) {
    const literal = normalize(text), bare = literal.replace(/^(?:my|the) /, '')
    const found = entries.filter(e => {
      const name = normalize(e.device.name || '')
      return name && (name === literal || name === bare || e.alias.replace(/^(?:my|the) /, '') === bare)
    })
    return found.length === 1 && found[0].unique ? found[0] : undefined
  }
  function query({ scope, type, port }: EntityQuery) {
    let pool = entries
    if (scope && 'among' in scope) {
      const members = scope.among.map(resolve)
      if (members.length < 2 || members.some(e => !e || (type && e.device.type !== type)) || new Set(members).size !== members.length)
        return 'Name distinct, unambiguous devices of the requested type after “among”.'
      pool = entries.filter(e => members.includes(e))
    } else if (scope) {
      let room: string
      if ('in' in scope) room = normalize(scope.in)
      else {
        const id = scope.sameRoomAs === 'origin' ? context.originId : context.pictureId
        room = entries.find(e => e.unique && e.device.id === id)?.room ?? ''
      }
      if (!room) return 'The reference device needs a known room assignment.'
      pool = entries.filter(e => e.room === room)
    }
    const result = pool.filter(e => (!type || e.device.type === type) && (!port || portCount(e.device, port.medium, port.direction) > 0))
    if (result.some(e => !e.unique)) return 'Missing or duplicate device IDs prevent a reliable comparison.'
    return result
  }
  return { entries, query, resolve }
}

export function parseScope(kind?: string, text?: string): Scope | undefined {
  if (!text) return
  if (kind?.toLowerCase() === 'among') return { among: text.split(/,\s*| and /i) }
  switch (normalize(text)) {
    case 'this room': case 'my room': return { sameRoomAs: 'origin' }
    case 'same room as the current picture': return { sameRoomAs: 'picture' }
    default: return { in: text }
  }
}
