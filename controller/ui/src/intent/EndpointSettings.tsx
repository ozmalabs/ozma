import { useState } from 'react'
import type { Endpoint } from './contextGraph'
import { clearMemory, saveMemory, validMemory, type EndpointHint } from './endpointMemory'

export function EndpointSettings({ devices, userId, hints, originId, update }: {
  devices: Endpoint[]; userId: string; hints: EndpointHint[]; originId: string
  update: (hints: EndpointHint[], originId: string) => void
}) {
  const [id, setId] = useState('')
  const [alias, setAlias] = useState('')
  const [room, setRoom] = useState('')
  const [apps, setApps] = useState('')
  const [gpu, setGpu] = useState('')
  const [message, setMessage] = useState('')
  const device = devices.find(d => d.id === id)
  function select(value: string) {
    setId(value)
    const hint = hints.find(h => h.deviceId === value)
    setAlias(hint?.alias ?? '')
    setRoom(hint?.room ?? '')
    setApps(hint?.capabilities?.apps?.join(', ') ?? '')
    setGpu(hint?.capabilities?.dedicatedGpu?.toString() ?? '')
    setMessage('')
  }
  function apply() {
    if (!device?.name) return
    const remaining = hints.filter(h => h.deviceId !== id)
    const names = apps.split(',').map(s => s.trim()).filter(Boolean)
    if (names.length > 32 || names.some(s => s.length > 64)) {
      setMessage('Enter up to 32 application names, each at most 64 characters.')
      return
    }
    if (alias.trim() || room.trim() || names.length || gpu) {
      remaining.push({ deviceId: id, name: device.name, alias: alias.trim(), room: room.trim(),
        capabilities: device.type === 'node' ? { apps: names, dedicatedGpu: gpu ? gpu === 'true' : undefined } : undefined })
    }
    const next = validMemory({ hints: remaining, originId: '' }, devices)
    if (remaining.length !== next.hints.length) {
      setMessage('Check the device and use a short, distinct alias.')
      return
    }
    update(next.hints, originId)
    setMessage('Updated for this visit.')
  }
  function store(clear: boolean) {
    if (!userId) return
    try {
      if (clear) {
        if (!clearMemory(userId, localStorage)) throw Error('Storage unavailable')
        update([], '')
        select('')
      } else {
        const list = hints.slice()
        const origin = devices.find(d => d.id === originId)
        if (origin?.name && !list.some(h => h.deviceId === originId)) {
          list.push({ deviceId: originId, name: origin.name, alias: '', room: '' })
        }
        const checked = validMemory({ hints: list, originId }, devices)
        if (checked.hints.length !== list.length || checked.originId !== originId || !saveMemory(userId, checked, localStorage)) throw Error('Storage unavailable')
      }
      setMessage(clear ? 'Saved settings removed.' : 'Saved for this account in this browser.')
    } catch { setMessage('Could not change saved settings. Check browser storage and device names.') }
  }
  return <details className="w-full">
    <summary className="cursor-pointer">Rooms and personal names</summary>
    <p className="my-2">Give devices names such as “workstation” or “usual headphones”. A room can have multiple devices. Ambiguous requests need a device name.</p>
    <div className="flex flex-wrap items-center gap-2">
      <select className="bg-oz-bg p-1" aria-label="Device to describe" value={id} onChange={e => select(e.target.value)}>
        <option value="">Choose a device</option>
        {devices.filter(d => d.name).map(d => <option key={d.id} value={d.id}>{d.name} ({d.id})</option>)}
      </select>
      <input aria-label="Personal name" className="bg-oz-bg p-1" placeholder="Personal name" disabled={!device} maxLength={48} value={alias} onChange={e => setAlias(e.target.value)} />
      <input aria-label="Room" className="bg-oz-bg p-1" placeholder="Room" disabled={!device} maxLength={48} value={room} onChange={e => setRoom(e.target.value)} />
      {device?.type === 'node' && <>
        <p className="w-full">Describe the machine running the node, not a separate computer attached by HDMI. These declarations are yours and are not verified automatically. Unlisted apps remain unknown.</p>
        <label>Installed apps <input className="bg-oz-bg p-1" placeholder="Blender, Krita" maxLength={2112} value={apps} onChange={e => setApps(e.target.value)} /></label>
        <label>Dedicated GPU <select className="bg-oz-bg p-1" value={gpu} onChange={e => setGpu(e.target.value)}>
          <option value="">Unknown</option><option value="true">Yes</option><option value="false">No</option>
        </select></label>
      </>}
      <button type="button" className="text-oz-primary" disabled={!device} onClick={apply}>Apply to preview</button>
    </div>
    <ul>{hints.filter(h => h.alias || h.room || h.capabilities).map(h => <li key={h.deviceId}>{[h.name,h.alias,h.room,
      h.capabilities?.apps?.join(', '), h.capabilities?.dedicatedGpu === undefined ? '' : `Dedicated GPU: ${h.capabilities.dedicatedGpu ? 'yes' : 'no'}`].filter(Boolean).join(' · ')}</li>)}</ul>
    {userId ? <div className="mt-2 space-x-3">
      <p>Save applied names, rooms, app and GPU declarations and “Here” only on a trusted browser. These settings are stored locally in plain text.</p>
      <button type="button" className="text-oz-primary" onClick={() => store(false)}>Save device settings</button>
      <button type="button" onClick={() => store(true)}>Forget device settings</button>
    </div> : <p>Changes are for this visit only. Sign in to save device settings.</p>}
    <p role="status">{message}</p>
  </details>
}
