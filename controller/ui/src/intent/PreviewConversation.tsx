import { useState } from 'react'
import type { GraphPreview, RequestContext, StreamProposal, replyToPreview } from './graphPreview'
import StreamReview from './StreamReview'

type Turn = Pick<GraphPreview, 'question' | 'delta' | 'summary'>
const historyLimit = 20

function edgeKey(s: StreamProposal) {
  return JSON.stringify([s.medium, s.source.id, s.destination.id, s.intent])
}

function ChangeReview({ before, after }: { before: StreamProposal[]; after: StreamProposal[] }) {
  const oldKeys = new Set(before.map(edgeKey))
  const newKeys = new Set(after.map(edgeKey))
  const groups = {
    Added: after.filter(s => !oldKeys.has(edgeKey(s))),
    Removed: before.filter(s => !newKeys.has(edgeKey(s))),
    Preserved: after.filter(s => oldKeys.has(edgeKey(s))),
  }
  return <div className="text-sm">
    <strong>Changes to this preview</strong>
    {Object.entries(groups).map(([label, edges]) => <p key={label}>{label}: {edges.map(s =>
      `${s.medium}: ${s.source.name} → ${s.destination.name}`).join('; ') || 'none'}</p>)}
  </div>
}

export default function PreviewConversation({ initial, devices, catalog, context, follow, discard }: {
  initial: Turn; devices: Parameters<typeof replyToPreview>[3]; catalog: Parameters<typeof replyToPreview>[2]
  context: RequestContext; follow: (sourceId: string, displayId: string) => void; discard: () => void
}) {
  const [history, setHistory] = useState<Turn[]>(() => initial.delta && !initial.question ? [initial] : [])
  const [index, setIndex] = useState(history.length - 1)
  const [pending, setPending] = useState<Turn | null>(initial.question ? initial : null)
  const [before, setBefore] = useState<StreamProposal[]>()
  const [reply, setReply] = useState('')
  const [message, setMessage] = useState('')
  const [busy, setBusy] = useState(false)
  const [revision, setRevision] = useState(0)
  const current = history[index]
  const turn = pending ?? current
  const delta = current?.delta
  const videos = delta?.streams.filter(s => s.medium === 'video') ?? []
  const editable = delta && !delta.streams.some(s => s.medium === 'hid')
  const question = turn.question

  function clearInput() {
    setReply('')
    setMessage('')
  }
  function cancelQuestion() {
    if (!current) return discard()
    setPending(null)
    clearInput()
  }
  function move(step: -1 | 1) {
    clearInput()
    if (!history[index + step]) {
      setMessage(step === -1 ? 'Nothing to undo.' : 'Nothing to redo.')
      return
    }
    setBefore(delta?.streams)
    setIndex(index + step)
    setRevision(n => n + 1)
  }
  async function submit(answer: string | { id: string }) {
    if (busy) return
    if (typeof answer === 'string') {
      const text = answer.trim().toLowerCase().replace(/[.!?]+$/, '').replace(/\s+/g, ' ')
      const command = /^(?:please )?(undo|redo)(?: (?:that|this|the|my))?(?: last)?(?: (?:change|edit|step|action))?$/.exec(text)
      if (command) {
        if (question) {
          if (current && command[1] === 'undo') return cancelQuestion()
          setMessage('Resolve or cancel this clarification first.')
          return
        }
        return move(command[1] === 'undo' ? -1 : 1)
      }
      if (question && current && /^(?:cancel(?: clarification)?|neither|none of them|never mind|nevermind)$/.test(text)) return cancelQuestion()
    }
    setBusy(true)
    try {
      const { replyToPreview } = await import('./graphPreview')
      const next = await replyToPreview(turn, answer, catalog, devices, context)
      if (next.discarded) {
        if (question && current) return cancelQuestion()
        setHistory([])
        setIndex(-1)
        setBefore(undefined)
        setPending(next)
      } else if (next.question) {
        setPending(next)
      } else if (next.delta && !next.delta.streams.some(s => s.medium === 'hid')) {
        const updated = [...history.slice(Math.max(0, index + 1 - historyLimit), index + 1), next]
        setBefore(delta?.streams)
        setHistory(updated)
        setIndex(updated.length - 1)
        setPending(null)
        setRevision(n => n + 1)
      } else {
        if (next.delta) return setMessage('Preview unchanged. Request keyboard and mouse separately.')
        setMessage(`Preview unchanged. ${next.summary}`)
        return
      }
      clearInput()
    } catch { setMessage('Could not check this reply. Preview unchanged.') }
    finally { setBusy(false) }
  }
  return <div className="space-y-2">
    <p className="text-oz-muted">{turn.summary}</p>
    {delta && <StreamReview key={revision} delta={delta} />}
    {delta && before && !question && <ChangeReview before={before} after={delta.streams} />}
    {editable && !question && <div className="flex gap-3">
      <button type="button" disabled={busy || index === 0} onClick={() => move(-1)}>Undo</button>
      <button type="button" disabled={busy || index === history.length - 1} onClick={() => move(1)}>Redo</button>
    </div>}
    {question && <div className="flex flex-wrap gap-3">
      {question.choices.map(d => <button type="button" className="text-oz-primary" disabled={busy} key={d.id}
        onClick={() => submit({ id: d.id })}>{d.name} ({d.id})</button>)}
      <button type="button" disabled={busy} onClick={cancelQuestion}>{current ? 'Cancel clarification' : 'Neither'}</button>
    </div>}
    {(question || editable) && <div className="flex flex-wrap gap-2">
      <input className="min-w-0 flex-1 bg-oz-bg p-2" aria-label="Reply to preview" maxLength={256} disabled={busy}
        placeholder={question ? 'Choose an option or type a reply' : 'Suggest a change, undo or redo'}
        value={reply} onChange={e => setReply(e.target.value)} onKeyDown={e => {
          if (e.key === 'Enter' && !e.nativeEvent.isComposing) { e.preventDefault(); if (reply.trim()) void submit(reply) }
        }} />
      <button type="button" className="text-oz-primary" disabled={busy || !reply.trim()} onClick={() => submit(reply)}>Update preview</button>
    </div>}
    {message && <p>{message}</p>}
    {!question && videos.map(video => <button type="button" className="block text-oz-primary" key={edgeKey(video)}
      disabled={busy} onClick={() => follow(video.source.id, video.destination.id)}>
      Follow up on this video preview{videos.length > 1 && `: ${video.source.name} (${video.source.id}) → ${video.destination.name} (${video.destination.id})`}
    </button>)}
  </div>
}
