import { useState } from 'react'
import { descriptions, goals, validateActivity, type Activity } from './conditionalVideo'

const blank: Activity = { name: '', rank: 'bytes', required: '', preferred: '' }
const key = (user: string) => `ozma.activities.v1:${user}`
const limit = 24

export function readActivities(user: string): Activity[] {
  if (!user || !user.trim() || /^anonymous$/i.test(user)) return []
  try {
    const raw = localStorage.getItem(key(user))
    if (!raw || raw.length > 65536) return []
    const list = JSON.parse(raw)
    if (!Array.isArray(list) || list.length > limit) return []
    const result: Activity[] = []
    for (const value of list) {
      const item = validateActivity(value)
      if (typeof item === 'string' || result.some(a => a.name === item.name)) return []
      result.push(item)
    }
    return result
  } catch { return [] }
}

export default function ActivitySettings({ user, activities, update }: {
  user: string; activities: Activity[]; update: (next: Activity[]) => void
}) {
  const [draft, setDraft] = useState(blank)
  const [editing, setEditing] = useState('')
  const [message, setMessage] = useState('')
  function select(item: Activity) {
    setEditing(item.name)
    setDraft(item)
    setMessage('')
  }
  function save(remove: boolean) {
    if (!user.trim() || /^anonymous$/i.test(user)) return
    const next = activities.filter(item => item.name !== editing)
    if (!remove) {
      const item = validateActivity(draft)
      if (typeof item === 'string') return setMessage(item)
      if (next.some(a => a.name === item.name)) return setMessage('That name already exists. Select the activity to edit it.')
      if (next.length >= limit) return setMessage(`Remove an activity before adding more than ${limit}.`)
      next.push(item)
    }
    try {
      if (next.length) localStorage.setItem(key(user), JSON.stringify(next))
      else localStorage.removeItem(key(user))
    } catch { return setMessage('Browser storage unavailable. No settings changed.') }
    update(next)
    select(blank)
    setMessage(remove ? 'Activity deleted.' : 'Activity saved in this browser.')
  }
  return <details className="w-full">
    <summary className="cursor-pointer">Activity goals</summary>
    <p className="my-2">Built in: {Object.entries(goals).map(([name, field]) => `${name} (${descriptions[field]})`).join(' · ')}</p>
    <p>Try “Find a computer in Office for video editing”. Activity rankings estimate resource availability only.</p>
    {user && !/^anonymous$/i.test(user) ? <div className="my-2 space-y-2">
      <p>Personal activities are saved in plain text for this account on this browser. Required filters always apply. A request can replace the preference or ranking.</p>
      <p>Try “Blender installed and at least 16 GB of free memory” or “a dedicated GPU”. Add your own app and GPU declarations under Rooms and personal names.</p>
      <div className="flex flex-wrap gap-3">
        <button type="button" onClick={() => select(blank)}>New activity</button>
        {activities.map(a => <button key={a.name} type="button" className="text-oz-primary" onClick={() => select(a)}>Edit {a.name}</button>)}
      </div>
      <div className="grid gap-2 sm:grid-cols-2">
        <label>Activity name<input className="block w-full bg-oz-bg p-2" maxLength={48} placeholder="animation" value={draft.name} onChange={e => setDraft({...draft, name:e.target.value})} /></label>
        <label>Rank by<select className="block w-full bg-oz-bg p-2" value={draft.rank} onChange={e => setDraft({...draft, rank:e.target.value as Activity['rank']})}>
          {Object.entries(descriptions).map(([field, label]) => <option key={field} value={field}>{label}</option>)}
        </select></label>
        <label>Required filters (optional)<input className="block w-full bg-oz-bg p-2" maxLength={256} placeholder="at least 16 GB of free memory" value={draft.required} onChange={e => setDraft({...draft, required:e.target.value})} /></label>
        <label>Preferred filters (optional)<input className="block w-full bg-oz-bg p-2" maxLength={256} placeholder="under 40% GPU usage or under 10 ms latency" value={draft.preferred} onChange={e => setDraft({...draft, preferred:e.target.value})} /></label>
      </div>
      <button type="button" className="mr-4 text-oz-primary" onClick={() => save(false)}>Save activity</button>
      {editing && <button type="button" onClick={() => save(true)}>Delete activity</button>}
      <p role="status">{message}</p>
    </div> : <p>Sign in to save personal activities.</p>}
  </details>
}
