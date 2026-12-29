export type Capabilities = { apps?: string[]; dedicatedGpu?: boolean }
export type EndpointHint = { deviceId: string; name: string; alias: string; room: string; capabilities?: Capabilities }
export type EndpointMemory = { originId: string; hints: EndpointHint[] }

const empty = (): EndpointMemory => ({ originId: '', hints: [] })
const maxStoredLength = 256 * 1024

function text(value: unknown, limit: number): value is string {
  return typeof value === 'string' && value.length <= limit && !/[\x00-\x1f\x7f-\x9f]/.test(value)
}

function id(value: unknown): value is string {
  return text(value, 256) && !!value && value === value.trim()
}

function key(userId: string) {
  return id(userId) && !/^anonymous$/i.test(userId) ? `ozma.endpointMemory.v1:${userId}` : ''
}

function sanitize(memory: EndpointMemory): EndpointMemory {
  if (!Array.isArray(memory?.hints) || memory.hints.length > 256) return empty()
  // Count even malformed rows so a duplicate can never win by array order.
  const rows = new Map<string, EndpointHint | null>()
  for (const hint of memory.hints) {
    if (!id(hint?.deviceId)) continue
    const { deviceId, name, alias, room } = hint
    if (rows.has(deviceId) || !text(name, 256) || !name.trim() || !text(alias, 80) || !text(room, 80)) {
      rows.set(deviceId, null)
      continue
    }
    const row: EndpointHint = { deviceId, name, alias: alias.trim(), room: room.trim() }
    const apps = hint.capabilities?.apps
    const gpu = hint.capabilities?.dedicatedGpu
    if (Array.isArray(apps) && apps.length <= 32 && apps.every(app => text(app, 64) && app.trim())) {
      row.capabilities = { apps: [...new Set(apps.map(app => app.trim().toLowerCase()))] }
    }
    if (typeof gpu === 'boolean') row.capabilities = { ...row.capabilities, dedicatedGpu: gpu }
    rows.set(deviceId, row)
  }
  const hints = [...rows.values()].filter((row): row is EndpointHint => row !== null)
  return { originId: rows.get(memory.originId) ? memory.originId : '', hints }
}

export function readMemory(userId: string, storage: Storage): EndpointMemory {
  const k = key(userId)
  if (!k) return empty()
  try {
    const raw = storage.getItem(k)
    return raw && raw.length <= maxStoredLength ? sanitize(JSON.parse(raw)) : empty()
  } catch {
    return empty()
  }
}

export function saveMemory(userId: string, memory: EndpointMemory, storage: Storage): boolean {
  const k = key(userId)
  if (!k) return false
  const raw = JSON.stringify(sanitize(memory))
  try {
    if (raw.length > maxStoredLength) return false
    storage.setItem(k, raw)
    return true
  } catch { return false }
}

export function clearMemory(userId: string, storage: Storage): boolean {
  const k = key(userId)
  if (!k) return false
  try {
    storage.removeItem(k)
    return true
  } catch { return false }
}

// Keep every matching endpoint for shared rooms and aliases. The caller must
// require a unique candidate before binding a label. Even an origin with no
// labels needs a hint carrying its name snapshot to detect renames.
export function validMemory(memory: EndpointMemory, devices: { id: string; name?: string }[]): EndpointMemory {
  const saved = sanitize(memory)
  const names = new Map<string, string | undefined>()
  for (const device of devices) {
    if (!id(device?.id)) continue
    names.set(device.id, names.has(device.id) ? undefined : device.name)
  }
  const hints = saved.hints.filter(h => names.get(h.deviceId) === h.name)
  return { originId: hints.some(h => h.deviceId === saved.originId) ? saved.originId : '', hints }
}
