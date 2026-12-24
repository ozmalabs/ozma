import test from 'node:test'
import assert from 'node:assert/strict'
import {
  INTENT_OP,
  INTENT_OUTCOME,
  INTENT_STATE,
  type MediaIntentCore,
} from '../src/media/intentCore'
import {
  BrowserPlaybackOwner,
  PLAYBACK_OWNER_ID_KEY,
  PlaybackLeaseError,
  applyAudioDestination,
  getStablePlaybackOwnerId,
  listAudioDestinations,
  supportsAudioDestinationSelection,
  type PlaybackOwnerSnapshot,
  type PlaybackOwnerTimers,
} from '../src/media/playbackOwner'

import { createMockMediaIntentCore } from './helpers/mockIntentCore'

const flush = () => new Promise<void>(resolve => setImmediate(resolve))

function jsonResponse(data: unknown, status = 200): Response {
  return new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  })
}

class FakeTimers {
  nowMs = 0
  private nextId = 1
  private tasks = new Map<number, { fn: () => void; at: number; interval: number | null }>()

  readonly api: PlaybackOwnerTimers = {
    setInterval: (fn, ms) => {
      const id = this.nextId++
      this.tasks.set(id, { fn, at: this.nowMs + ms, interval: ms })
      return id
    },
    clearInterval: id => { this.tasks.delete(id as number) },
    setTimeout: (fn, ms) => {
      const id = this.nextId++
      this.tasks.set(id, { fn, at: this.nowMs + ms, interval: null })
      return id
    },
    clearTimeout: id => { this.tasks.delete(id as number) },
    now: () => this.nowMs,
  }

  tick(ms: number): void {
    const target = this.nowMs + ms
    for (let guard = 0; guard < 10_000; guard += 1) {
      let due: { id: number; fn: () => void; at: number; interval: number | null } | null = null
      for (const [id, task] of this.tasks) {
        if (task.at <= target && (!due || task.at < due.at)) {
          due = { id, ...task }
        }
      }
      if (!due) break
      this.nowMs = due.at
      if (due.interval !== null) {
        const task = this.tasks.get(due.id)
        if (task) task.at += due.interval
      } else {
        this.tasks.delete(due.id)
      }
      due.fn()
    }
    this.nowMs = target
  }

  pendingCount(): number {
    return this.tasks.size
  }
}

interface ApiCall {
  url: string
  method: string
  body: any
  keepalive: boolean
}

interface EventBody {
  session_id: string
  generation: number
  lease_token: string
  sequence: number
  event: string
  position_ms: number
}

function createFakeApi() {
  let generation = 0
  const calls: ApiCall[] = []
  const events: EventBody[] = []
  const api = {
    calls,
    events,
    openOverride: null as null | ((body: any) => Response | Promise<Response>),
    eventOverride: null as null | ((body: EventBody, index: number) => Response | Promise<Response> | undefined),
    async fetchImpl(input: string, init?: RequestInit): Promise<Response> {
      const url = String(input)
      const body = init?.body ? JSON.parse(String(init.body)) : null
      calls.push({
        url,
        method: init?.method ?? 'GET',
        body,
        keepalive: init?.keepalive === true,
      })
      if (url === '/api/v1/media/playback/open') {
        if (api.openOverride) return await api.openOverride(body)
        generation += 1
        return jsonResponse({
          session_id: `lease-${generation}`,
          generation,
          lease_token: `secret-token-${generation}`,
        })
      }
      if (url === '/api/v1/media/playback/event') {
        if (api.eventOverride) {
          const overridden = await api.eventOverride(body as EventBody, calls.length - 1)
          if (overridden) return overridden
        }
        events.push(body as EventBody)
        return jsonResponse({
          state: body.event,
          generation: body.generation,
          sequence: body.sequence,
        })
      }
      return jsonResponse({ detail: 'not found' }, 404)
    },
  }
  return api
}

class FakeVideo {
  currentTime = 12.5
  duration = 120
  ended = false
  paused = true
  error: { code: number } | null = null
  src = ''
  sinkId: string | null = null
  private listeners = new Map<string, Set<() => void>>()

  addEventListener(type: string, listener: () => void, options?: AddEventListenerOptions | boolean): void {
    const set = this.listeners.get(type) ?? new Set<() => void>()
    this.listeners.set(type, set)
    const signal = typeof options === 'object' ? options?.signal : undefined
    if (signal) {
      if (signal.aborted) return
      signal.addEventListener('abort', () => this.removeEventListener(type, listener), { once: true })
    }
    set.add(listener)
  }

  removeEventListener(type: string, listener: () => void): void {
    this.listeners.get(type)?.delete(listener)
  }

  emit(type: string): void {
    if (type === 'ended') this.ended = true
    for (const listener of [...(this.listeners.get(type) ?? [])]) listener()
  }

  async play(): Promise<void> {
    this.paused = false
    this.ended = false
  }

  pause(): void {
    this.paused = true
  }

  load(): void {}

  removeAttribute(name: string): void {
    if (name === 'src') this.src = ''
  }

  async setSinkId(id: string): Promise<void> {
    this.sinkId = id
  }
}

function createRecordingCore(options: Parameters<typeof createMockMediaIntentCore>[0] = {}) {
  const raw = createMockMediaIntentCore(options)
  const dispatched: Array<[number, number, number, number]> = []
  const core: MediaIntentCore = {
    reset: () => raw.reset(),
    state: () => raw.state(),
    dispatch: (op, generation, sequence) => {
      const result = raw.dispatch(op, generation, sequence)
      dispatched.push([op, generation, sequence, result])
      return result
    },
    ...(raw.admissionBuffer ? { admissionBuffer: () => raw.admissionBuffer!() } : {}),
    ...(raw.admitPlaybackJson ? { admitPlaybackJson: length => raw.admitPlaybackJson!(length) } : {}),
    ...(raw.writeMemory ? { writeMemory: (offset, bytes) => raw.writeMemory!(offset, bytes) } : {}),
  }
  return { core, dispatched, raw }
}

test('stable owner id persists per storage and never appears in snapshots with lease token', async () => {
  const backing = new Map<string, string>()
  const storage = {
    getItem: (key: string) => backing.get(key) ?? null,
    setItem: (key: string, value: string) => { backing.set(key, value) },
  } as unknown as Storage
  const first = getStablePlaybackOwnerId(storage)
  const second = getStablePlaybackOwnerId(storage)
  assert.equal(first, second)
  assert.ok(first.length > 0)
  assert.equal(backing.get(PLAYBACK_OWNER_ID_KEY), first)

  const timers = new FakeTimers()
  const api = createFakeApi()
  const { core } = createRecordingCore()
  const snapshots: PlaybackOwnerSnapshot[] = []
  const owner = new BrowserPlaybackOwner({
    core,
    coreSource: 'mock',
    ownerId: first,
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    onStateChange: snapshot => snapshots.push(snapshot),
    statusAvailable: () => true,
    stopReachable: () => true,
  })
  const snapshot = await owner.openLease({
    offerId: 'offer:one', encoderId: 'direct', destinationId: 'default',
  })
  assert.ok(!JSON.stringify(snapshot).includes('secret-token'))
  assert.ok(!JSON.stringify(snapshots).includes('secret-token'))
  assert.equal(snapshot.state, INTENT_STATE.READY)
  assert.equal(snapshot.leaseActive, true)
  assert.deepEqual(snapshot.binding, {
    offerId: 'offer:one',
    encoderId: 'direct',
    destinationId: 'default',
    generation: 1,
    sessionId: 'lease-1',
    ownerId: first,
  })
  assert.deepEqual(api.calls[0], {
    url: '/api/v1/media/playback/open',
    method: 'POST',
    body: {
      offer_id: 'offer:one',
      owner_id: first,
      encoder_id: 'direct',
      destination_id: 'default',
    },
    keepalive: false,
  })
  await owner.closeActive('closed')
})

test('explicit controls dispatch requests without optimism and observations confirm state', async () => {
  const timers = new FakeTimers()
  const api = createFakeApi()
  const { core, dispatched } = createRecordingCore()
  const snapshots: PlaybackOwnerSnapshot[] = []
  const owner = new BrowserPlaybackOwner({
    core,
    coreSource: 'mock',
    ownerId: 'owner:test',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    onStateChange: snapshot => snapshots.push(snapshot),
    statusAvailable: () => true,
    stopReachable: () => true,
  })
  await owner.openLease({ offerId: 'offer:one', encoderId: 'direct', destinationId: 'default' })
  const video = new FakeVideo()
  assert.equal(owner.attachMedia(video as unknown as HTMLMediaElement), true)

  const play = await owner.requestPlay(video as unknown as HTMLMediaElement)
  assert.equal(play.accepted, true)
  assert.deepEqual(dispatched.at(-1), [INTENT_OP.REQUEST_PLAY, 1, 1, INTENT_OUTCOME.PENDING_ACTION])
  assert.equal(owner.getSnapshot().state, INTENT_STATE.READY)
  assert.equal(owner.getSnapshot().pending, INTENT_OP.REQUEST_PLAY)
  assert.equal(api.events.length, 0)

  video.emit('playing')
  await flush()
  assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)
  assert.equal(owner.getSnapshot().pending, null)
  assert.deepEqual(dispatched.at(-1), [INTENT_OP.OBSERVED_PLAYING, 1, 2, INTENT_OUTCOME.OBSERVATION])
  assert.deepEqual(api.events[0], {
    session_id: 'lease-1',
    generation: 1,
    lease_token: 'secret-token-1',
    sequence: 1,
    event: 'playing',
    position_ms: 12_500,
  })

  const pause = owner.requestPause(video as unknown as HTMLMediaElement)
  assert.equal(pause.accepted, true)
  assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)
  assert.equal(owner.getSnapshot().pending, INTENT_OP.REQUEST_PAUSE)
  assert.deepEqual(dispatched.at(-1), [INTENT_OP.REQUEST_PAUSE, 1, 3, INTENT_OUTCOME.PENDING_ACTION])
  video.emit('pause')
  await flush()
  assert.equal(owner.getSnapshot().state, INTENT_STATE.PAUSED)
  assert.deepEqual(dispatched.at(-1), [INTENT_OP.OBSERVED_PAUSED, 1, 4, INTENT_OUTCOME.OBSERVATION])
  assert.equal(api.events[1].sequence, 2)
  assert.equal(api.events[1].event, 'paused')

  const seek = owner.requestSeek(video as unknown as HTMLMediaElement, 40)
  assert.equal(seek.accepted, true)
  assert.equal(video.currentTime, 40)
  assert.equal(owner.getSnapshot().state, INTENT_STATE.PAUSED)
  assert.equal(owner.getSnapshot().pending, INTENT_OP.REQUEST_SEEK)
  assert.deepEqual(dispatched.at(-1), [INTENT_OP.REQUEST_SEEK, 1, 5, INTENT_OUTCOME.PENDING_ACTION])
  video.emit('seeked')
  await flush()
  assert.equal(owner.getSnapshot().state, INTENT_STATE.PAUSED)
  assert.deepEqual(dispatched.at(-1), [INTENT_OP.OBSERVED_SEEKED, 1, 6, INTENT_OUTCOME.OBSERVATION])
  assert.equal(api.events[2].sequence, 3)
  assert.equal(api.events[2].event, 'seeked')
  assert.equal(api.events[2].position_ms, 40_000)

  // A stale queued playing event without a pending request is ignored.
  const before = dispatched.length
  video.emit('playing')
  await flush()
  assert.equal(dispatched.length, before)
  assert.equal(owner.getSnapshot().state, INTENT_STATE.PAUSED)

  const stop = owner.requestStop()
  assert.equal(stop.accepted, true)
  assert.deepEqual(dispatched.at(-1), [INTENT_OP.REQUEST_STOP, 1, 7, INTENT_OUTCOME.PENDING_ACTION])
  await owner.closeActive('closed')
  assert.equal(api.events.at(-1)?.event, 'closed')
  assert.equal(api.events.at(-1)?.sequence, 4)
  assert.deepEqual(dispatched.at(-1), [INTENT_OP.UNBIND, 1, 8, INTENT_OUTCOME.BINDING_CHANGE])
  assert.equal(owner.getSnapshot().state, INTENT_STATE.UNKNOWN)
  assert.equal(owner.getSnapshot().binding, null)
  assert.equal((await owner.requestPlay(video as unknown as HTMLMediaElement)).accepted, false)
  assert.equal(timers.pendingCount(), 0)
})

test('ended and failed release the lease immediately and replay requires a fresh binding', async () => {
  for (const eventName of ['ended', 'failed'] as const) {
    const timers = new FakeTimers()
    const api = createFakeApi()
    const { core, dispatched } = createRecordingCore()
    const lost: string[] = []
    const owner = new BrowserPlaybackOwner({
      core,
      coreSource: 'mock',
      ownerId: 'owner:test',
      fetchImpl: api.fetchImpl,
      timers: timers.api,
      onLeaseLost: reason => lost.push(reason),
      statusAvailable: () => true,
      stopReachable: () => true,
    })
    await owner.openLease({ offerId: 'offer:one', encoderId: 'direct', destinationId: 'default' })
    const video = new FakeVideo()
    owner.attachMedia(video as unknown as HTMLMediaElement)
    await owner.requestPlay(video as unknown as HTMLMediaElement)
    video.emit('playing')
    await flush()
    if (eventName === 'failed') {
      assert.equal(owner.observeFailure('media failed'), true)
    } else {
      video.emit('ended')
    }
    await flush()
    assert.equal(owner.getSnapshot().state, eventName === 'ended' ? INTENT_STATE.ENDED : INTENT_STATE.FAILED)
    assert.equal(owner.hasActiveLease(), false)
    assert.equal(owner.getSnapshot().leaseActive, false)
    assert.ok(owner.getSnapshot().binding)
    const dispatchedBefore = dispatched.length
    video.emit('playing')
    video.emit('pause')
    await flush()
    assert.equal(dispatched.length, dispatchedBefore)
    assert.equal((await owner.requestPlay(video as unknown as HTMLMediaElement)).accepted, false)
    assert.equal(api.events.at(-1)?.event, eventName)
    // Ending/failing is terminal service-side, so closeActive must not send closed.
    const eventsBeforeClose = api.events.length
    await owner.closeActive('closed')
    assert.equal(api.events.length, eventsBeforeClose)
    assert.equal(lost.length, 0)
    assert.equal(owner.getSnapshot().binding, null)
    // Replay opens a new controller lease and binds a strictly higher generation.
    const replay = await owner.openLease({
      offerId: 'offer:one', encoderId: 'direct', destinationId: 'default',
    })
    assert.equal(replay.binding?.generation, 2)
    assert.equal(replay.state, INTENT_STATE.READY)
    assert.deepEqual(dispatched.at(-1), [INTENT_OP.BIND, 2, 0, INTENT_OUTCOME.BINDING_CHANGE])
    const newVideo = new FakeVideo()
    owner.attachMedia(newVideo as unknown as HTMLMediaElement)
    await owner.requestPlay(newVideo as unknown as HTMLMediaElement)
    newVideo.emit('playing')
    await flush()
    assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)
    assert.deepEqual(dispatched.at(-2), [INTENT_OP.REQUEST_PLAY, 2, 1, INTENT_OUTCOME.PENDING_ACTION])
    assert.deepEqual(dispatched.at(-1), [INTENT_OP.OBSERVED_PLAYING, 2, 2, INTENT_OUTCOME.OBSERVATION])
    await owner.closeActive('closed')
  }
})

test('heartbeat renews the lease every 20 seconds and only heartbeat refreshes TTL', async () => {
  const timers = new FakeTimers()
  const api = createFakeApi()
  const { core } = createRecordingCore()
  const lost: string[] = []
  const owner = new BrowserPlaybackOwner({
    core,
    coreSource: 'mock',
    ownerId: 'owner:test',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    onLeaseLost: reason => lost.push(reason),
    statusAvailable: () => true,
    stopReachable: () => true,
  })
  const video = new FakeVideo()
  await owner.openLease({ offerId: 'offer:one', encoderId: 'direct', destinationId: 'default' })
  owner.attachMedia(video as unknown as HTMLMediaElement)
  await owner.requestPlay(video as unknown as HTMLMediaElement)
  // A non-heartbeat event confirms state but does not extend the 60s lease.
  video.emit('playing')
  await flush()
  assert.ok(api.events.some(entry => entry.event === 'playing'))
  timers.tick(19_999)
  assert.equal(owner.hasActiveLease(), true)
  timers.tick(1)
  await flush()
  assert.equal(api.events.at(-1)?.event, 'heartbeat')
  assert.equal(api.events.at(-1)?.sequence, 2)
  assert.equal(owner.hasActiveLease(), true)
  // Renewed at t=20s until t=80s; ticks at 40s and 60s renew again.
  timers.tick(40_000)
  await flush()
  timers.tick(19_000)
  await flush()
  assert.equal(owner.hasActiveLease(), true)
  assert.ok(api.events.filter(entry => entry.event === 'heartbeat').length >= 3)
  assert.equal(lost.length, 0)
  await owner.closeActive('closed')
  assert.equal(timers.pendingCount(), 0)
})

test('lease expires without heartbeat renewal and refuses further controls', async () => {
  const timers = new FakeTimers()
  const api = createFakeApi()
  api.eventOverride = body => {
    if (body.event === 'heartbeat') return jsonResponse({ detail: 'temporarily unavailable' }, 503)
    return undefined
  }
  const { core, dispatched } = createRecordingCore()
  const lost: string[] = []
  const owner = new BrowserPlaybackOwner({
    core,
    coreSource: 'mock',
    ownerId: 'owner:test',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    onLeaseLost: reason => lost.push(reason),
    statusAvailable: () => true,
    stopReachable: () => true,
  })
  await owner.openLease({ offerId: 'offer:one', encoderId: 'direct', destinationId: 'default' })
  const video = new FakeVideo()
  owner.attachMedia(video as unknown as HTMLMediaElement)
  await owner.requestPlay(video as unknown as HTMLMediaElement)
  video.src = '/api/v1/media/offers/offer/stream'
  video.emit('playing')
  await flush()
  assert.equal(video.paused, false)
  timers.tick(20_000)
  await flush()
  timers.tick(40_000)
  await flush()
  assert.equal(lost.length, 1)
  assert.match(lost[0], /expired/i)
  assert.equal(owner.getSnapshot().state, INTENT_STATE.UNKNOWN)
  assert.equal(owner.getSnapshot().binding, null)
  assert.equal(owner.hasActiveLease(), false)
  // Expiry physically stops the attached media element as well as unbinding.
  assert.equal(video.paused, true)
  assert.equal(video.src, '')
  const before = dispatched.length
  assert.equal((await owner.requestPlay(video as unknown as HTMLMediaElement)).accepted, false)
  assert.equal(dispatched.length, before)
  video.emit('play')
  assert.equal(video.paused, true)
  assert.equal(timers.pendingCount(), 0)
})

test('local expiry uses heartbeat send time, not receipt time', async () => {
  const timers = new FakeTimers()
  const api = createFakeApi()
  let resolveFirstHeartbeat: ((response: Response) => void) | null = null
  const firstHeartbeat = new Promise<Response>(resolve => { resolveFirstHeartbeat = resolve })
  let heartbeatCount = 0
  api.eventOverride = body => {
    if (body.event !== 'heartbeat') return undefined
    heartbeatCount += 1
    if (heartbeatCount === 1) return firstHeartbeat
    return jsonResponse({ detail: 'unavailable' }, 503)
  }
  const { core } = createRecordingCore()
  const lost: string[] = []
  const owner = new BrowserPlaybackOwner({
    core,
    coreSource: 'mock',
    ownerId: 'owner:test',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    onLeaseLost: reason => lost.push(reason),
    statusAvailable: () => true,
    stopReachable: () => true,
  })
  await owner.openLease({ offerId: 'offer:one', encoderId: 'direct', destinationId: 'default' })
  timers.tick(20_000)
  await flush()
  // Heartbeat was sent at t=20s but the response arrives at t=25s.
  timers.tick(5_000)
  resolveFirstHeartbeat?.(jsonResponse({ state: 'heartbeat', generation: 1, sequence: 1 }))
  await flush()
  assert.equal(owner.getSnapshot().leaseExpiresAt, 80_000)
  assert.equal(owner.hasActiveLease(), true)
  timers.tick(54_999)
  await flush()
  assert.equal(owner.hasActiveLease(), true)
  assert.equal(lost.length, 0)
  timers.tick(1)
  await flush()
  assert.equal(owner.hasActiveLease(), false)
  assert.equal(lost.length, 1)
  assert.match(lost[0], /expired/i)
})

test('serializes feedback, closes replacement leases first and aborts stale media listeners', async () => {
  const timers = new FakeTimers()
  const api = createFakeApi()
  const { core, dispatched } = createRecordingCore()
  const owner = new BrowserPlaybackOwner({
    core,
    coreSource: 'mock',
    ownerId: 'owner:test',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    statusAvailable: () => true,
    stopReachable: () => true,
  })
  await owner.openLease({ offerId: 'offer:one', encoderId: 'direct', destinationId: 'default' })
  const video = new FakeVideo()
  owner.attachMedia(video as unknown as HTMLMediaElement)
  await owner.requestPlay(video as unknown as HTMLMediaElement)

  let releasePlaying: ((response: Response) => void) | null = null
  const playingResponse = new Promise<Response>(resolve => { releasePlaying = resolve })
  api.eventOverride = body => {
    if (body.event === 'playing') return playingResponse
    return undefined
  }
  video.emit('playing')
  owner.requestPause(video as unknown as HTMLMediaElement)
  video.emit('pause')
  await flush()
  const eventCalls = () => api.calls.filter(call => call.url === '/api/v1/media/playback/event')
  assert.equal(eventCalls().length, 1)
  releasePlaying?.(jsonResponse({ state: 'playing', generation: 1, sequence: 1 }))
  await flush()
  await flush()
  const sent = eventCalls()
  assert.equal(sent.length, 2)
  assert.equal(sent[0].body.event, 'playing')
  assert.equal(sent[1].body.event, 'paused')
  assert.equal(sent[0].body.sequence, 1)
  assert.equal(sent[1].body.sequence, 2)

  const playingEventsBeforeClose = api.events.length
  await owner.closeActive('closed')
  const allAfterClose = eventCalls()
  assert.equal(allAfterClose.at(-1)?.body.event, 'closed')
  assert.equal(allAfterClose.at(-1)?.body.sequence, 3)
  assert.ok(api.events.length >= playingEventsBeforeClose)
  // Old media listener was aborted; stale events cannot dispatch.
  const beforeStale = dispatched.length
  video.emit('playing')
  video.emit('seeked')
  await flush()
  assert.equal(dispatched.length, beforeStale)
  assert.equal(api.calls.filter(call => call.url === '/api/v1/media/playback/open').length, 1)

  const second = await owner.openLease({
    offerId: 'offer:two', encoderId: 'hls:two', destinationId: 'speaker:two',
  })
  assert.equal(second.binding?.generation, 2)
  assert.equal(second.binding?.encoderId, 'hls:two')
  assert.equal(second.binding?.destinationId, 'speaker:two')
  assert.deepEqual(api.calls.at(-1)?.body, {
    offer_id: 'offer:two',
    owner_id: 'owner:test',
    encoder_id: 'hls:two',
    destination_id: 'speaker:two',
  })
  await owner.closeActive('closed')
})

test('opening a replacement lease closes the active lease before issuing open', async () => {
  const timers = new FakeTimers()
  const api = createFakeApi()
  const { core, dispatched } = createRecordingCore()
  const owner = new BrowserPlaybackOwner({
    core,
    coreSource: 'mock',
    ownerId: 'owner:test',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    statusAvailable: () => true,
    stopReachable: () => true,
  })
  await owner.openLease({ offerId: 'offer:one', encoderId: 'direct', destinationId: 'default' })
  const second = await owner.openLease({
    offerId: 'offer:two', encoderId: 'hls:two', destinationId: 'default',
  })
  assert.equal(second.binding?.generation, 2)
  const writes = api.calls.filter(call => (
    call.url === '/api/v1/media/playback/open'
    || call.url === '/api/v1/media/playback/event'
  ))
  assert.deepEqual(writes.map(call => call.url), [
    '/api/v1/media/playback/open',
    '/api/v1/media/playback/event',
    '/api/v1/media/playback/open',
  ])
  assert.equal(writes[1].body.event, 'closed')
  assert.equal(writes[1].body.session_id, 'lease-1')
  assert.equal(writes[1].body.sequence, 1)
  assert.deepEqual(dispatched.filter(entry => entry[0] === INTENT_OP.BIND), [
    [INTENT_OP.BIND, 1, 0, INTENT_OUTCOME.BINDING_CHANGE],
    [INTENT_OP.BIND, 2, 0, INTENT_OUTCOME.BINDING_CHANGE],
  ])
  await owner.closeActive('closed')
})

test('controller restart resetting generation to 1 still allows a fresh local binding', async () => {
  const timers = new FakeTimers()
  const api = createFakeApi()
  let openCount = 0
  api.openOverride = () => {
    openCount += 1
    // Simulates a controller restart: service generation resets to 1.
    return jsonResponse({
      session_id: `restart-session-${openCount}`,
      generation: 1,
      lease_token: `restart-token-${openCount}`,
    })
  }
  const { core, dispatched } = createRecordingCore()
  const owner = new BrowserPlaybackOwner({
    core,
    coreSource: 'mock',
    ownerId: 'owner:test',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    statusAvailable: () => true,
    stopReachable: () => true,
  })
  const first = await owner.openLease({
    offerId: 'offer:one', encoderId: 'direct', destinationId: 'default',
  })
  assert.equal(first.binding?.generation, 1)
  assert.deepEqual(dispatched.filter(entry => entry[0] === INTENT_OP.BIND), [
    [INTENT_OP.BIND, 1, 0, INTENT_OUTCOME.BINDING_CHANGE],
  ])
  await owner.closeActive('closed')

  const second = await owner.openLease({
    offerId: 'offer:two', encoderId: 'direct', destinationId: 'default',
  })
  assert.equal(second.binding?.generation, 1)
  assert.equal(second.state, INTENT_STATE.READY)
  // Local WASM generation advances independently of the reset service generation.
  assert.deepEqual(dispatched.filter(entry => entry[0] === INTENT_OP.BIND), [
    [INTENT_OP.BIND, 1, 0, INTENT_OUTCOME.BINDING_CHANGE],
    [INTENT_OP.BIND, 2, 0, INTENT_OUTCOME.BINDING_CHANGE],
  ])
  const video = new FakeVideo()
  owner.attachMedia(video as unknown as HTMLMediaElement)
  await owner.requestPlay(video as unknown as HTMLMediaElement)
  assert.deepEqual(dispatched.at(-1), [INTENT_OP.REQUEST_PLAY, 2, 1, INTENT_OUTCOME.PENDING_ACTION])
  video.emit('playing')
  await flush()
  assert.deepEqual(dispatched.at(-1), [INTENT_OP.OBSERVED_PLAYING, 2, 2, INTENT_OUTCOME.OBSERVATION])
  assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)
  const playingEvent = api.calls.filter(call => (
    call.url === '/api/v1/media/playback/event' && call.body.event === 'playing'
  )).at(-1)
  // Wire payload keeps the controller's service generation.
  assert.equal(playingEvent?.body.generation, 1)
  assert.equal(playingEvent?.body.session_id, 'restart-session-2')
  assert.equal(playingEvent?.body.sequence, 1)
  await owner.closeActive('closed')
})

test('service 409 conflict on open refuses playback without binding', async () => {
  const timers = new FakeTimers()
  const api = createFakeApi()
  api.openOverride = () => jsonResponse({ detail: 'Playback owner already has an active writer' }, 409)
  const { core, dispatched } = createRecordingCore()
  const lost: string[] = []
  const owner = new BrowserPlaybackOwner({
    core,
    coreSource: 'mock',
    ownerId: 'owner:test',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    onLeaseLost: reason => lost.push(reason),
    statusAvailable: () => true,
    stopReachable: () => true,
  })
  await assert.rejects(
    () => owner.openLease({ offerId: 'offer:one', encoderId: 'direct', destinationId: 'default' }),
    (error: unknown) => {
      assert.ok(error instanceof PlaybackLeaseError)
      assert.equal(error.status, 409)
      assert.match(error.message, /active writer/)
      return true
    },
  )
  assert.equal(dispatched.length, 0)
  assert.equal(owner.getSnapshot().state, INTENT_STATE.UNKNOWN)
  assert.equal(owner.getSnapshot().binding, null)
  assert.equal(owner.hasActiveLease(), false)
  assert.equal(lost.length, 0)
  assert.equal(timers.pendingCount(), 0)
})

test('lease loss on event receipt invalidates binding and stops accepting feedback', async () => {
  const timers = new FakeTimers()
  const api = createFakeApi()
  api.eventOverride = body => {
    if (body.event === 'playing') return jsonResponse({ detail: 'Playback session generation is stale' }, 409)
    return undefined
  }
  const { core, dispatched } = createRecordingCore()
  const lost: string[] = []
  const owner = new BrowserPlaybackOwner({
    core,
    coreSource: 'mock',
    ownerId: 'owner:test',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    onLeaseLost: reason => lost.push(reason),
    statusAvailable: () => true,
    stopReachable: () => true,
  })
  await owner.openLease({ offerId: 'offer:one', encoderId: 'direct', destinationId: 'default' })
  const video = new FakeVideo()
  owner.attachMedia(video as unknown as HTMLMediaElement)
  await owner.requestPlay(video as unknown as HTMLMediaElement)
  video.src = '/api/v1/media/offers/offer/stream'
  video.emit('playing')
  await flush()
  assert.equal(lost.length, 1)
  assert.match(lost[0], /409/)
  assert.equal(owner.getSnapshot().state, INTENT_STATE.UNKNOWN)
  assert.equal(owner.getSnapshot().binding, null)
  assert.equal(owner.hasActiveLease(), false)
  assert.equal(video.paused, true)
  assert.equal(video.src, '')
  assert.deepEqual(dispatched.at(-1), [INTENT_OP.UNBIND, 1, 3, INTENT_OUTCOME.BINDING_CHANGE])
  const before = dispatched.length
  assert.equal((await owner.requestPlay(video as unknown as HTMLMediaElement)).accepted, false)
  video.emit('playing')
  await flush()
  assert.equal(dispatched.length, before)
  assert.equal(timers.pendingCount(), 0)
})

test('destination selection applies setSinkId and fails closed when unsupported', async () => {
  const supported = new FakeVideo() as unknown as HTMLVideoElement & { sinkId: string | null }
  await applyAudioDestination(supported, 'sink:one')
  assert.equal(supported.sinkId, 'sink:one')
  await applyAudioDestination(supported, 'default')
  assert.equal(supported.sinkId, '')

  const unsupported = {
    currentTime: 0, duration: 0, ended: false, paused: true, error: null,
    addEventListener() {}, removeEventListener() {}, play: async () => {}, pause() {},
    load() {}, removeAttribute() {},
  } as unknown as HTMLVideoElement
  await applyAudioDestination(unsupported, 'default')
  await assert.rejects(() => applyAudioDestination(unsupported, 'sink:one'), /does not support/)

  assert.equal(typeof supportsAudioDestinationSelection(), 'boolean')
  const destinations = await listAudioDestinations()
  assert.ok(Array.isArray(destinations))
})

test('runtime I2 admission gates initial play with exact flat JSON and does not auto-confirm', async () => {
  const timers = new FakeTimers()
  const api = createFakeApi()
  const { core, dispatched, raw } = createRecordingCore()
  const owner = new BrowserPlaybackOwner({
    core,
    coreSource: 'mock',
    ownerId: 'owner:admission',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    statusAvailable: () => true,
    stopReachable: () => true,
  })
  await owner.openLease({
    offerId: 'offer:one', encoderId: 'direct', destinationId: 'sink:one',
  })
  const video = new FakeVideo()
  owner.attachMedia(video as unknown as HTMLMediaElement)
  const play = await owner.requestPlay(video as unknown as HTMLMediaElement)
  assert.equal(play.accepted, true)
  assert.equal(raw.admissions.length, 1)
  const admission = raw.admissions[0]
  assert.equal(admission.result, 1)
  assert.equal(admission.raw, JSON.stringify({
    owner_id: 'owner:admission',
    encoder_id: 'direct',
    destination_id: 'sink:one',
    session_id: 'lease-1',
    generation: 1,
    sequence: 0,
    feedback: true,
    writer_count: 1,
    stop_reachable: true,
    status_available: true,
    operation: 'play',
    state: 'ready',
  }))
  assert.equal(Object.keys(JSON.parse(admission.raw)).length, 12)
  // The request is pending; only the actual playing observation confirms it.
  assert.equal(owner.getSnapshot().state, INTENT_STATE.READY)
  assert.equal(owner.getSnapshot().pending, INTENT_OP.REQUEST_PLAY)
  assert.equal(dispatched.at(-1)?.[0], INTENT_OP.REQUEST_PLAY)
  video.emit('playing')
  await flush()
  assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)

  const pause = owner.requestPause(video as unknown as HTMLMediaElement)
  assert.equal(pause.accepted, true)
  assert.deepEqual(raw.admissions.at(-1)?.payload, {
    owner_id: 'owner:admission',
    encoder_id: 'direct',
    destination_id: 'sink:one',
    session_id: 'lease-1',
    generation: 1,
    sequence: 2,
    feedback: true,
    writer_count: 1,
    stop_reachable: true,
    status_available: true,
    operation: 'pause',
    state: 'playing',
  })
  video.emit('pause')
  await flush()
  assert.equal(owner.getSnapshot().state, INTENT_STATE.PAUSED)

  const seek = owner.requestSeek(video as unknown as HTMLMediaElement, 30)
  assert.equal(seek.accepted, true)
  assert.deepEqual(raw.admissions.at(-1)?.payload, {
    owner_id: 'owner:admission',
    encoder_id: 'direct',
    destination_id: 'sink:one',
    session_id: 'lease-1',
    generation: 1,
    sequence: 4,
    feedback: true,
    writer_count: 1,
    stop_reachable: true,
    status_available: true,
    operation: 'seek',
    state: 'paused',
  })
  video.emit('seeked')
  await flush()

  const resume = await owner.requestPlay(video as unknown as HTMLMediaElement, { operation: 'resume' })
  assert.equal(resume.accepted, true)
  assert.equal(raw.admissions.at(-1)?.payload?.operation, 'resume')
  assert.equal(raw.admissions.at(-1)?.payload?.state, 'paused')
  assert.ok((raw.admissions.at(-1)?.payload?.sequence ?? 0) > 0)
  await owner.closeActive('closed')
})

test('status_available=false refuses play with no effect and explicit stop/teardown stays safe', async () => {
  const timers = new FakeTimers()
  const api = createFakeApi()
  const { core, dispatched, raw } = createRecordingCore({
    admissionDecision: payload => (
      Boolean(payload && typeof payload === 'object' && (payload as { status_available?: unknown }).status_available === true)
    ),
  })
  const owner = new BrowserPlaybackOwner({
    core,
    coreSource: 'mock',
    ownerId: 'owner:no-status',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    statusAvailable: () => false,
    stopReachable: () => true,
  })
  await owner.openLease({
    offerId: 'offer:one', encoderId: 'direct', destinationId: 'default',
  })
  const video = new FakeVideo()
  owner.attachMedia(video as unknown as HTMLMediaElement)
  const before = dispatched.length
  const play = await owner.requestPlay(video as unknown as HTMLMediaElement)
  assert.equal(play.accepted, false)
  assert.match(play.reason ?? '', /admission/i)
  assert.equal(raw.admissions.at(-1)?.payload?.status_available, false)
  assert.equal(raw.admissions.at(-1)?.payload?.stop_reachable, true)
  assert.equal(dispatched.length, before)
  assert.equal(owner.getSnapshot().state, INTENT_STATE.READY)
  assert.equal(owner.getSnapshot().pending, null)
  assert.equal(video.paused, true)
  assert.equal(api.events.length, 0)

  // Explicit stop and teardown remain safe even when admission refuses.
  const stop = owner.requestStop()
  assert.equal(stop.accepted, true)
  assert.equal(raw.admissions.at(-1)?.payload?.operation, 'stop')
  assert.equal(raw.admissions.at(-1)?.result, 0)
  await owner.closeActive('closed')
  assert.equal(owner.hasActiveLease(), false)
  assert.equal(owner.getSnapshot().state, INTENT_STATE.UNKNOWN)
  assert.equal(api.events.at(-1)?.event, 'closed')
  assert.equal(video.paused, true)
  assert.equal(video.src, '')
})

test('missing admission exports and stale status surfaces fail closed without blocking teardown', async () => {
  for (const setup of [
    () => createRecordingCore({ omitAdmissionExports: true }),
    () => createRecordingCore({ admissionOffset: -1 }),
    () => createRecordingCore({ admissionResult: 0 }),
  ]) {
    const timers = new FakeTimers()
    const api = createFakeApi()
    const { core, dispatched } = setup()
    const owner = new BrowserPlaybackOwner({
      core,
      coreSource: 'mock',
      ownerId: 'owner:broken-gate',
      fetchImpl: api.fetchImpl,
      timers: timers.api,
      statusAvailable: () => true,
      stopReachable: () => true,
    })
    await owner.openLease({
      offerId: 'offer:one', encoderId: 'direct', destinationId: 'default',
    })
    const video = new FakeVideo()
    owner.attachMedia(video as unknown as HTMLMediaElement)
    const before = dispatched.length
    const play = await owner.requestPlay(video as unknown as HTMLMediaElement)
    assert.equal(play.accepted, false)
    assert.equal(dispatched.length, before)
    assert.equal(video.paused, true)
    assert.equal(owner.getSnapshot().pending, null)
    await owner.closeActive('closed')
    assert.equal(owner.hasActiveLease(), false)
    assert.equal(api.events.at(-1)?.event, 'closed')
    assert.equal(video.paused, true)
  }
})

test('stale media signals and native play bypass cannot dispatch requests or confirm state', async () => {
  const timers = new FakeTimers()
  const api = createFakeApi()
  const { core, dispatched } = createRecordingCore()
  const owner = new BrowserPlaybackOwner({
    core,
    coreSource: 'mock',
    ownerId: 'owner:signals',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    statusAvailable: () => true,
    stopReachable: () => true,
  })
  await owner.openLease({
    offerId: 'offer:one', encoderId: 'direct', destinationId: 'default',
  })
  const video = new FakeVideo()
  owner.attachMedia(video as unknown as HTMLMediaElement)
  const before = dispatched.length

  // Native HTML controls/script play without an admitted pending request are
  // stopped and never converted into a request or observation.
  await video.play()
  video.emit('play')
  assert.equal(video.paused, true)
  video.emit('playing')
  video.emit('pause')
  video.emit('seeking')
  video.emit('seeked')
  await flush()
  assert.equal(dispatched.length, before)
  assert.equal(owner.getSnapshot().state, INTENT_STATE.READY)
  assert.equal(owner.getSnapshot().pending, null)

  // A real admitted request still works and stale/native signals after it are inert.
  const play = await owner.requestPlay(video as unknown as HTMLMediaElement)
  assert.equal(play.accepted, true)
  video.emit('play')
  assert.equal(video.paused, false)
  video.emit('playing')
  await flush()
  assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)
  const afterPlaying = dispatched.length
  video.emit('seeking')
  video.emit('seeked')
  video.emit('pause')
  await flush()
  assert.equal(dispatched.length, afterPlaying)
  assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)
  await owner.closeActive('closed')
})
