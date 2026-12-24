import test from 'node:test'
import assert from 'node:assert/strict'
import {
  INTENT_OP,
  INTENT_OUTCOME,
  INTENT_STATE,
} from '../src/media/intentCore'
import {
  BrowserPlaybackOwner,
  applyAudioDestination,
  type AudioDestination,
  type PlaybackOwnerTimers,
} from '../src/media/playbackOwner'
import {
  createAudioOutputMonitor,
  type MediaDevicesLike,
} from '../src/media/audioOutputMonitor'
import { hlsFailureMessage } from '../src/media/hlsFailure'
import { loadRecordedRealIntentCore } from './helpers/realIntentCore'

const flush = () => new Promise<void>(resolve => setImmediate(resolve))

async function waitFor(predicate: () => boolean, message: string): Promise<void> {
  for (let attempt = 0; attempt < 100; attempt += 1) {
    if (predicate()) return
    await flush()
  }
  throw new Error(`Timed out waiting for ${message}`)
}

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

interface EventBody {
  session_id: string
  generation: number
  lease_token: string
  sequence: number
  event: string
  position_ms: number
}

interface ReceiptBody {
  state: string
  generation: number
  sequence: number
}

interface ApiCall {
  url: string
  method: string
  body: any
  keepalive: boolean
}

function createFakeApi() {
  let generation = 0
  const calls: ApiCall[] = []
  const eventRequests: EventBody[] = []
  const receipts: Array<ReceiptBody & { event: string; session_id: string }> = []
  let eventAttempt = 0
  const api = {
    calls,
    eventRequests,
    receipts,
    openOverride: null as null | ((body: any) => Response | Promise<Response>),
    eventOverride: null as null | ((
      body: EventBody,
      attempt: number,
    ) => Response | Promise<Response> | undefined),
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
        eventAttempt += 1
        const eventBody = body as EventBody
        eventRequests.push(eventBody)
        if (api.eventOverride) {
          const overridden = await api.eventOverride(eventBody, eventAttempt)
          if (overridden) return overridden
        }
        const receipt: ReceiptBody = {
          state: eventBody.event,
          generation: eventBody.generation,
          sequence: eventBody.sequence,
        }
        receipts.push({ ...receipt, event: eventBody.event, session_id: eventBody.session_id })
        return jsonResponse(receipt)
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
  misreportSinkId: string | null = null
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
    this.sinkId = this.misreportSinkId !== null ? this.misreportSinkId : id
  }
}

class FakeMediaDevices {
  devices: Array<{ deviceId: string; kind: string; label: string }> = [
    { deviceId: 'default', kind: 'audiooutput', label: 'System default' },
    { deviceId: 'sink:one', kind: 'audiooutput', label: 'Sink One' },
    { deviceId: 'sink:two', kind: 'audiooutput', label: 'Sink Two' },
  ]
  private listeners = new Map<string, Set<() => void>>()

  readonly mediaDevices: MediaDevicesLike = {
    enumerateDevices: async () => this.devices as unknown as MediaDeviceInfo[],
    addEventListener: (type, listener) => {
      const set = this.listeners.get(type) ?? new Set<() => void>()
      this.listeners.set(type, set)
      if (typeof listener === 'function') set.add(listener as () => void)
    },
    removeEventListener: (type, listener) => {
      if (typeof listener === 'function') this.listeners.get(type)?.delete(listener as () => void)
    },
  }

  async listDestinations(): Promise<AudioDestination[]> {
    return this.devices
      .filter(device => device.kind === 'audiooutput')
      .map(device => ({ id: device.deviceId, label: device.label }))
  }

  emit(type: string): void {
    for (const listener of [...(this.listeners.get(type) ?? [])]) listener()
  }

  listenerCount(type: string): number {
    return this.listeners.get(type)?.size ?? 0
  }
}

async function createRealOwnerFixture() {
  const recorded = await loadRecordedRealIntentCore()
  if (!recorded) return null
  const timers = new FakeTimers()
  const api = createFakeApi()
  const lost: string[] = []
  const owner = new BrowserPlaybackOwner({
    core: recorded.core,
    coreSource: 'wasm',
    ownerId: 'owner:browser-i5',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    onLeaseLost: reason => lost.push(reason),
    statusAvailable: () => true,
    stopReachable: () => true,
  })
  const devices = new FakeMediaDevices()
  const selected: string[] = []
  const lostReasons: string[] = []
  let selection = 'sink:one'
  const video = new FakeVideo()
  video.sinkId = 'sink:one'
  const monitor = createAudioOutputMonitor({
    mediaDevices: devices.mediaDevices,
    video,
    listDestinations: () => devices.listDestinations(),
    getActiveBinding: () => {
      if (!owner.hasActiveLease()) return null
      const binding = owner.getSnapshot().binding
      return binding
        ? {
            destinationId: binding.destinationId,
            generation: binding.generation,
            sessionId: binding.sessionId,
          }
        : null
    },
    onDestinations: next => selected.splice(0, selected.length, ...next.map(item => item.id)),
    onOutputLost: reason => {
      lostReasons.push(reason)
      selection = ''
      void owner.invalidate(reason, { release: 'lost', keepalive: true })
    },
  })
  monitor.start()
  await monitor.refresh()
  await flush()
  return {
    recorded,
    timers,
    api,
    lost,
    owner,
    devices,
    video,
    monitor,
    selected,
    lostReasons,
    getSelection: () => selection,
    setSelection: (value: string) => { selection = value },
  }
}

function openCalls(api: ReturnType<typeof createFakeApi>): ApiCall[] {
  return api.calls.filter(call => call.url === '/api/v1/media/playback/open')
}

test('devicechange output loss explicitly releases, records real WASM effects/receipts, stops timers and never auto-replays', async (t) => {
  const fixture = await createRealOwnerFixture()
  if (!fixture) {
    t.skip('public/media-intent.wasm has not been built yet')
    return
  }
  const { recorded, timers, api, lost, owner, devices, video, monitor, lostReasons } = fixture
  try {
    assert.deepEqual((await monitor.refresh()).map(item => item.id), [
      'default', 'sink:one', 'sink:two',
    ])
    await owner.openLease({
      offerId: 'offer:one', encoderId: 'direct', destinationId: 'sink:one',
    })
    assert.equal(owner.attachMedia(video as unknown as HTMLMediaElement), true)
    const play = await owner.requestPlay(video as unknown as HTMLMediaElement)
    assert.equal(play.accepted, true)
    // Real WASM accepts the explicit request as a pending effect without
    // optimistically confirming playback.
    assert.deepEqual(recorded.dispatched.at(-1), {
      op: INTENT_OP.REQUEST_PLAY,
      generation: 1,
      sequence: 1,
      result: INTENT_OUTCOME.PENDING_ACTION,
      stateAfter: INTENT_STATE.READY,
    })
    assert.equal(owner.getSnapshot().state, INTENT_STATE.READY)

    video.emit('playing')
    await flush()
    assert.deepEqual(recorded.dispatched.at(-1), {
      op: INTENT_OP.OBSERVED_PLAYING,
      generation: 1,
      sequence: 2,
      result: INTENT_OUTCOME.OBSERVATION,
      stateAfter: INTENT_STATE.PLAYING,
    })
    assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)
    assert.deepEqual(api.receipts.at(-1), {
      state: 'playing',
      generation: 1,
      sequence: 1,
      event: 'playing',
      session_id: 'lease-1',
    })
    assert.equal(owner.getSnapshot().serviceState, 'playing')
    assert.equal(owner.getSnapshot().binding?.destinationId, 'sink:one')
    assert.equal(owner.hasActiveLease(), true)
    assert.ok(timers.pendingCount() >= 2)

    timers.tick(20_000)
    await flush()
    assert.equal(api.eventRequests.at(-1)?.event, 'heartbeat')
    assert.equal(api.eventRequests.at(-1)?.sequence, 2)
    assert.equal(owner.hasActiveLease(), true)

    // Simulate the selected physical output disappearing.
    devices.devices = devices.devices.filter(device => device.deviceId !== 'sink:one')
    devices.emit('devicechange')
    await waitFor(
      () => lostReasons.length === 1
        && api.eventRequests.at(-1)?.event === 'lost'
        && api.receipts.at(-1)?.event === 'lost',
      'devicechange output loss',
    )
    assert.match(lostReasons[0], /selected audio output "sink:one" is no longer available/)
    assert.equal(fixture.getSelection(), '')
    const lostRequest = api.eventRequests.at(-1)
    assert.deepEqual(lostRequest && {
      session_id: lostRequest.session_id,
      generation: lostRequest.generation,
      sequence: lostRequest.sequence,
      event: lostRequest.event,
    }, {
      session_id: 'lease-1',
      generation: 1,
      sequence: 3,
      event: 'lost',
    })
    const lostCall = api.calls.filter(call => (
      call.url === '/api/v1/media/playback/event'
      && call.body?.event === 'lost'
    )).at(-1)
    assert.equal(lostCall?.keepalive, true)
    assert.equal(api.eventRequests.some(entry => entry.event === 'closed'), false)
    assert.equal(openCalls(api).length, 1)
    assert.equal(lost.length, 0)

    assert.equal(owner.hasActiveLease(), false)
    assert.equal(owner.getSnapshot().binding, null)
    assert.equal(owner.getSnapshot().state, INTENT_STATE.UNKNOWN)
    assert.equal(recorded.state(), INTENT_STATE.UNKNOWN)
    assert.deepEqual(recorded.dispatched.at(-1), {
      op: INTENT_OP.UNBIND,
      generation: 1,
      sequence: 3,
      result: INTENT_OUTCOME.BINDING_CHANGE,
      stateAfter: INTENT_STATE.UNKNOWN,
    })
    assert.equal(video.paused, true)
    assert.equal(video.src, '')
    // Both heartbeat interval and expiry timeout are shut down.
    assert.equal(timers.pendingCount(), 0)

    const dispatchedBefore = recorded.dispatched.length
    const eventsBefore = api.eventRequests.length
    timers.tick(120_000)
    await flush()
    video.emit('playing')
    video.emit('seeked')
    video.emit('play')
    await flush()
    assert.equal(recorded.dispatched.length, dispatchedBefore)
    assert.equal(api.eventRequests.length, eventsBefore)
    assert.equal(openCalls(api).length, 1)
    assert.equal(owner.hasActiveLease(), false)
    assert.equal(video.paused, true)
  } finally {
    monitor.dispose()
    await owner.closeActive('closed')
  }
})

test('sinkchange detects an actual silent sink switch while matching sinkchange is ignored', async (t) => {
  const fixture = await createRealOwnerFixture()
  if (!fixture) {
    t.skip('public/media-intent.wasm has not been built yet')
    return
  }
  const { timers, api, owner, video, monitor, lostReasons } = fixture
  try {
    await owner.openLease({
      offerId: 'offer:one', encoderId: 'direct', destinationId: 'sink:one',
    })
    owner.attachMedia(video as unknown as HTMLMediaElement)
    await owner.requestPlay(video as unknown as HTMLMediaElement)
    video.emit('playing')
    await flush()
    assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)

    // A sinkchange whose observed sink still matches the binding is not loss.
    video.emit('sinkchange')
    await flush()
    assert.equal(lostReasons.length, 0)
    assert.equal(owner.hasActiveLease(), true)

    // The browser silently fell back to the system default sink.
    video.sinkId = ''
    video.emit('sinkchange')
    await waitFor(
      () => lostReasons.length === 1
        && api.eventRequests.at(-1)?.event === 'lost'
        && api.receipts.at(-1)?.event === 'lost',
      'sinkchange output loss',
    )
    assert.match(lostReasons[0], /selected audio output "sink:one" changed to "system default"/)
    assert.equal(fixture.getSelection(), '')
    assert.equal(api.eventRequests.filter(entry => entry.event === 'lost').length, 1)
    assert.equal(openCalls(api).length, 1)
    assert.equal(owner.hasActiveLease(), false)
    assert.equal(owner.getSnapshot().state, INTENT_STATE.UNKNOWN)
    assert.equal(timers.pendingCount(), 0)
    assert.equal(video.paused, true)
  } finally {
    monitor.dispose()
    await owner.closeActive('closed')
  }
})

test('unrelated devicechange refreshes outputs without invalidating the selected output', async (t) => {
  const fixture = await createRealOwnerFixture()
  if (!fixture) {
    t.skip('public/media-intent.wasm has not been built yet')
    return
  }
  const { timers, api, owner, devices, video, monitor, selected, lostReasons } = fixture
  try {
    await owner.openLease({
      offerId: 'offer:one', encoderId: 'direct', destinationId: 'sink:one',
    })
    owner.attachMedia(video as unknown as HTMLMediaElement)
    await owner.requestPlay(video as unknown as HTMLMediaElement)
    video.emit('playing')
    await flush()
    assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)

    devices.devices = devices.devices.filter(device => device.deviceId !== 'sink:two')
    devices.devices.push({ deviceId: 'sink:three', kind: 'audiooutput', label: 'Sink Three' })
    devices.emit('devicechange')
    await waitFor(() => selected.includes('sink:three'), 'refreshed destination list')
    await flush()
    assert.equal(selected.includes('sink:two'), false)
    assert.equal(lostReasons.length, 0)
    assert.equal(owner.hasActiveLease(), true)
    assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)
    assert.equal(api.eventRequests.some(entry => entry.event === 'lost'), false)
    assert.equal(openCalls(api).length, 1)
    assert.ok(timers.pendingCount() >= 2)
    timers.tick(20_000)
    await flush()
    assert.equal(api.eventRequests.at(-1)?.event, 'heartbeat')
    assert.equal(owner.hasActiveLease(), true)
  } finally {
    monitor.dispose()
    await owner.closeActive('closed')
  }
})

test('repeated loss of the same selected device is reported again for a new binding generation', async (t) => {
  const fixture = await createRealOwnerFixture()
  if (!fixture) {
    t.skip('public/media-intent.wasm has not been built yet')
    return
  }
  const { recorded, timers, api, owner, devices, video, monitor, lostReasons, selected } = fixture
  try {
    await owner.openLease({
      offerId: 'offer:one', encoderId: 'direct', destinationId: 'sink:one',
    })
    owner.attachMedia(video as unknown as HTMLMediaElement)
    await owner.requestPlay(video as unknown as HTMLMediaElement)
    video.emit('playing')
    await flush()

    devices.devices = devices.devices.filter(device => device.deviceId !== 'sink:one')
    devices.emit('devicechange')
    await waitFor(
      () => lostReasons.length === 1
        && api.receipts.at(-1)?.event === 'lost'
        && owner.getSnapshot().binding === null,
      'first same-device loss',
    )
    await flush()
    assert.equal(owner.hasActiveLease(), false)
    assert.equal(timers.pendingCount(), 0)

    // Restore the same device, require a new explicit selection and bind a new
    // controller/local generation with the same destination id.
    devices.devices = [
      { deviceId: 'default', kind: 'audiooutput', label: 'System default' },
      { deviceId: 'sink:one', kind: 'audiooutput', label: 'Sink One' },
      { deviceId: 'sink:two', kind: 'audiooutput', label: 'Sink Two' },
    ]
    fixture.setSelection('sink:one')
    await monitor.refresh()
    await waitFor(() => selected.includes('sink:one'), 'restored selected output')
    await flush()
    const rebound = await owner.openLease({
      offerId: 'offer:one', encoderId: 'direct', destinationId: 'sink:one',
    })
    assert.equal(rebound.binding?.destinationId, 'sink:one')
    assert.equal(rebound.binding?.sessionId, 'lease-2')
    assert.equal(rebound.binding?.generation, 2)
    assert.equal(rebound.state, INTENT_STATE.READY)
    assert.deepEqual(recorded.dispatched.at(-1), {
      op: INTENT_OP.BIND,
      generation: 2,
      sequence: 0,
      result: INTENT_OUTCOME.BINDING_CHANGE,
      stateAfter: INTENT_STATE.READY,
    })
    video.sinkId = 'sink:one'
    owner.attachMedia(video as unknown as HTMLMediaElement)
    await owner.requestPlay(video as unknown as HTMLMediaElement)
    video.emit('playing')
    await flush()
    assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)

    // Removing the same output id again must report loss for generation 2.
    devices.devices = devices.devices.filter(device => device.deviceId !== 'sink:one')
    devices.emit('devicechange')
    await waitFor(
      () => lostReasons.length === 2
        && api.receipts.at(-1)?.event === 'lost'
        && api.eventRequests.filter(entry => entry.event === 'lost').length === 2,
      'second same-device loss',
    )
    assert.match(lostReasons[1], /selected audio output "sink:one" is no longer available/)
    assert.deepEqual(
      api.eventRequests
        .filter(entry => entry.event === 'lost')
        .map(entry => ({ session_id: entry.session_id, generation: entry.generation })),
      [
        { session_id: 'lease-1', generation: 1 },
        { session_id: 'lease-2', generation: 2 },
      ],
    )
    assert.equal(openCalls(api).length, 2)
    assert.equal(fixture.getSelection(), '')
    assert.equal(owner.hasActiveLease(), false)
    assert.equal(owner.getSnapshot().state, INTENT_STATE.UNKNOWN)
    assert.equal(timers.pendingCount(), 0)
  } finally {
    monitor.dispose()
    await owner.closeActive('closed')
  }
})

test('prior-binding and stale enumeration refreshes cannot invalidate a newly bound generation', async (t) => {
  const recorded = await loadRecordedRealIntentCore()
  if (!recorded) {
    t.skip('public/media-intent.wasm has not been built yet')
    return
  }
  const timers = new FakeTimers()
  const api = createFakeApi()
  const owner = new BrowserPlaybackOwner({
    core: recorded.core,
    coreSource: 'wasm',
    ownerId: 'owner:browser-i5',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    statusAvailable: () => true,
    stopReachable: () => true,
  })
  const devices = new FakeMediaDevices()
  const pending: Array<{ resolve: (value: AudioDestination[]) => void }> = []
  const listDestinations = () => new Promise<AudioDestination[]>(resolve => {
    pending.push({ resolve })
  })
  const selected: string[] = []
  const lostReasons: string[] = []
  const video = new FakeVideo()
  video.sinkId = 'sink:one'
  const monitor = createAudioOutputMonitor({
    mediaDevices: devices.mediaDevices,
    video,
    listDestinations,
    getActiveBinding: () => {
      if (!owner.hasActiveLease()) return null
      const binding = owner.getSnapshot().binding
      return binding
        ? {
            destinationId: binding.destinationId,
            generation: binding.generation,
            sessionId: binding.sessionId,
          }
        : null
    },
    onDestinations: next => selected.splice(0, selected.length, ...next.map(item => item.id)),
    onOutputLost: reason => {
      lostReasons.push(reason)
      void owner.invalidate(reason, { release: 'lost' })
    },
  })
  try {
    monitor.start()
    pending.shift()?.resolve([
      { id: 'default', label: 'System default' },
      { id: 'sink:one', label: 'Sink One' },
    ])
    await flush()
    await flush()
    assert.deepEqual(selected, ['default', 'sink:one'])

    await owner.openLease({
      offerId: 'offer:one', encoderId: 'direct', destinationId: 'sink:one',
    })
    owner.attachMedia(video as unknown as HTMLMediaElement)
    await owner.requestPlay(video as unknown as HTMLMediaElement)
    video.emit('playing')
    await flush()

    // Devicechange enumeration starts under binding 1, then playback is
    // explicitly stopped and rebound to generation 2 before it resolves.
    devices.emit('devicechange')
    await flush()
    const priorBindingRefresh = pending.shift()
    assert.ok(priorBindingRefresh)
    await owner.closeActive('closed')
    const rebound = await owner.openLease({
      offerId: 'offer:one', encoderId: 'direct', destinationId: 'sink:one',
    })
    assert.equal(rebound.binding?.sessionId, 'lease-2')
    assert.equal(rebound.binding?.generation, 2)
    video.sinkId = 'sink:one'
    owner.attachMedia(video as unknown as HTMLMediaElement)

    // The old refresh resolves missing the output; it must not be evaluated
    // against the replacement binding.
    priorBindingRefresh.resolve([{ id: 'default', label: 'System default' }])
    await flush()
    await flush()
    assert.equal(lostReasons.length, 0)
    assert.equal(api.eventRequests.some(entry => entry.event === 'lost'), false)
    assert.equal(owner.hasActiveLease(), true)
    assert.equal(owner.getSnapshot().binding?.sessionId, 'lease-2')

    // Two enumerations overlap: the newer one resolves first and is applied.
    devices.emit('devicechange')
    await flush()
    const slowRefresh = pending.shift()
    assert.ok(slowRefresh)
    devices.emit('devicechange')
    await flush()
    const fastRefresh = pending.shift()
    assert.ok(fastRefresh)
    fastRefresh.resolve([
      { id: 'default', label: 'System default' },
      { id: 'sink:one', label: 'Sink One' },
      { id: 'sink:three', label: 'Sink Three' },
    ])
    await flush()
    await flush()
    assert.equal(selected.includes('sink:three'), true)

    // The stale sequence resolves late without overwriting destinations or
    // reporting loss.
    slowRefresh.resolve([{ id: 'default', label: 'System default' }])
    await flush()
    await flush()
    assert.equal(selected.includes('sink:one'), true)
    assert.equal(selected.includes('sink:three'), true)
    assert.equal(lostReasons.length, 0)
    assert.equal(api.eventRequests.some(entry => entry.event === 'lost'), false)
    assert.equal(owner.hasActiveLease(), true)
    assert.equal(owner.getSnapshot().binding?.sessionId, 'lease-2')
    assert.ok(timers.pendingCount() >= 2)

    // Start a refresh under binding 2, rebind to generation 3 and start a
    // newer refresh. The older binding-2 enumeration resolves last.
    devices.emit('devicechange')
    await flush()
    const priorGenerationRefresh = pending.shift()
    assert.ok(priorGenerationRefresh)
    await owner.closeActive('closed')
    const third = await owner.openLease({
      offerId: 'offer:one', encoderId: 'direct', destinationId: 'sink:one',
    })
    assert.equal(third.binding?.sessionId, 'lease-3')
    assert.equal(third.binding?.generation, 3)
    video.sinkId = 'sink:one'
    owner.attachMedia(video as unknown as HTMLMediaElement)
    await owner.requestPlay(video as unknown as HTMLMediaElement)
    video.emit('playing')
    await flush()
    assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)

    devices.emit('devicechange')
    await flush()
    const thirdRefresh = pending.shift()
    assert.ok(thirdRefresh)
    thirdRefresh.resolve([
      { id: 'default', label: 'System default' },
      { id: 'sink:one', label: 'Sink One' },
      { id: 'sink:four', label: 'Sink Four' },
    ])
    await flush()
    await flush()
    assert.equal(selected.includes('sink:four'), true)
    assert.equal(selected.includes('sink:one'), true)

    // The stale binding-2 result reports the output missing, but must neither
    // overwrite the binding-3 device list nor invalidate binding 3.
    priorGenerationRefresh.resolve([{ id: 'default', label: 'System default' }])
    await flush()
    await flush()
    assert.equal(selected.includes('sink:one'), true)
    assert.equal(selected.includes('sink:four'), true)
    assert.equal(lostReasons.length, 0)
    assert.equal(api.eventRequests.some(entry => entry.event === 'lost'), false)
    assert.equal(owner.hasActiveLease(), true)
    assert.equal(owner.getSnapshot().binding?.sessionId, 'lease-3')
    assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)
  } finally {
    monitor.dispose()
    await owner.closeActive('closed')
  }
})

test('HLS processing failure stops media/timers, sends failed, cancels stale events and rebinds fresh', async (t) => {
  const fixture = await createRealOwnerFixture()
  if (!fixture) {
    t.skip('public/media-intent.wasm has not been built yet')
    return
  }
  const { recorded, timers, api, owner, video, monitor } = fixture
  try {
    await owner.openLease({
      offerId: 'offer:one', encoderId: 'hls-session-1', destinationId: 'sink:one',
    })
    owner.attachMedia(video as unknown as HTMLMediaElement)
    await owner.requestPlay(video as unknown as HTMLMediaElement)
    video.emit('playing')
    await flush()
    assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)

    assert.equal(owner.observeFailure('HLS playback stopped: fragParsingError'), true)
    await flush()
    assert.equal(owner.getSnapshot().state, INTENT_STATE.FAILED)
    assert.equal(recorded.state(), INTENT_STATE.FAILED)
    assert.deepEqual(recorded.dispatched.at(-1), {
      op: INTENT_OP.OBSERVED_FAILED,
      generation: 1,
      sequence: 3,
      result: INTENT_OUTCOME.OBSERVATION,
      stateAfter: INTENT_STATE.FAILED,
    })
    assert.equal(api.eventRequests.at(-1)?.event, 'failed')
    assert.equal(api.eventRequests.at(-1)?.sequence, 2)
    assert.deepEqual(api.receipts.at(-1), {
      state: 'failed',
      generation: 1,
      sequence: 2,
      event: 'failed',
      session_id: 'lease-1',
    })
    assert.equal(owner.hasActiveLease(), false)
    assert.equal(video.paused, true)
    assert.equal(video.src, '')
    assert.equal(timers.pendingCount(), 0)

    const dispatchedBefore = recorded.dispatched.length
    const eventsBefore = api.eventRequests.length
    video.emit('playing')
    video.emit('pause')
    video.emit('seeked')
    await flush()
    assert.equal(recorded.dispatched.length, dispatchedBefore)
    assert.equal(api.eventRequests.length, eventsBefore)

    await owner.closeActive('closed')
    await flush()
    assert.equal(api.eventRequests.length, eventsBefore)
    assert.equal(owner.getSnapshot().binding, null)
    timers.tick(120_000)
    await flush()
    assert.equal(api.eventRequests.length, eventsBefore)
    assert.equal(openCalls(api).length, 1)

    // Explicit rebind after failure gets a fresh local generation; nothing is
    // inferred from the former player's terminal state.
    const rebound = await owner.openLease({
      offerId: 'offer:one', encoderId: 'hls-session-2', destinationId: 'sink:one',
    })
    assert.equal(rebound.binding?.generation, 2)
    assert.equal(rebound.state, INTENT_STATE.READY)
    assert.deepEqual(recorded.dispatched.at(-1), {
      op: INTENT_OP.BIND,
      generation: 2,
      sequence: 0,
      result: INTENT_OUTCOME.BINDING_CHANGE,
      stateAfter: INTENT_STATE.READY,
    })
    assert.equal(openCalls(api).length, 2)
    const reboundVideo = new FakeVideo()
    reboundVideo.sinkId = 'sink:one'
    owner.attachMedia(reboundVideo as unknown as HTMLMediaElement)
    // Stale events from the former player remain inert after rebind.
    video.emit('playing')
    await flush()
    assert.equal(owner.getSnapshot().state, INTENT_STATE.READY)
    await owner.requestPlay(reboundVideo as unknown as HTMLMediaElement)
    reboundVideo.emit('playing')
    await flush()
    assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)
    assert.equal(api.eventRequests.at(-1)?.session_id, 'lease-2')
    assert.equal(api.receipts.at(-1)?.session_id, 'lease-2')
  } finally {
    monitor.dispose()
    await owner.closeActive('closed')
  }
  assert.equal(timers.pendingCount(), 0)
})

test('stale feedback response after expiry and rebind cannot invalidate the replacement lease', async (t) => {
  const recorded = await loadRecordedRealIntentCore()
  if (!recorded) {
    t.skip('public/media-intent.wasm has not been built yet')
    return
  }
  const timers = new FakeTimers()
  const api = createFakeApi()
  const lost: string[] = []
  let resolveFirstPlaying: ((response: Response) => void) | null = null
  const firstPlaying = new Promise<Response>(resolve => { resolveFirstPlaying = resolve })
  api.eventOverride = (body, attempt) => {
    if (body.event === 'playing' && body.session_id === 'lease-1' && attempt === 1) {
      return firstPlaying
    }
    return undefined
  }
  const owner = new BrowserPlaybackOwner({
    core: recorded.core,
    coreSource: 'wasm',
    ownerId: 'owner:browser-i5',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    onLeaseLost: reason => lost.push(reason),
    statusAvailable: () => true,
    stopReachable: () => true,
  })
  try {
    await owner.openLease({
      offerId: 'offer:one', encoderId: 'direct', destinationId: 'default',
    })
    const firstVideo = new FakeVideo()
    owner.attachMedia(firstVideo as unknown as HTMLMediaElement)
    await owner.requestPlay(firstVideo as unknown as HTMLMediaElement)
    firstVideo.emit('playing')
    await flush()
    assert.equal(api.eventRequests.length, 1)

    // Expiry invalidates the first lease while its playing receipt is in flight.
    timers.tick(60_000)
    await flush()
    assert.equal(lost.length, 1)
    assert.match(lost[0], /expired/i)
    assert.equal(owner.hasActiveLease(), false)
    assert.equal(timers.pendingCount(), 0)

    const rebound = await owner.openLease({
      offerId: 'offer:two', encoderId: 'direct', destinationId: 'default',
    })
    assert.equal(rebound.binding?.generation, 2)
    assert.equal(rebound.state, INTENT_STATE.READY)
    assert.ok(timers.pendingCount() >= 2)
    const secondVideo = new FakeVideo()
    owner.attachMedia(secondVideo as unknown as HTMLMediaElement)
    const dispatchedBefore = recorded.dispatched.length

    resolveFirstPlaying?.(jsonResponse({ detail: 'Playback session generation is stale' }, 409))
    await flush()
    await flush()
    assert.equal(owner.hasActiveLease(), true)
    assert.equal(owner.getSnapshot().binding?.generation, 2)
    assert.equal(owner.getSnapshot().state, INTENT_STATE.READY)
    assert.equal(recorded.state(), INTENT_STATE.READY)
    assert.equal(recorded.dispatched.length, dispatchedBefore)
    assert.equal(lost.length, 1)
    assert.equal(openCalls(api).length, 2)
    // The queued old-lease heartbeat is cancelled too.
    assert.equal(api.eventRequests.some(entry => (
      entry.session_id === 'lease-1' && entry.event === 'heartbeat'
    )), false)

    await owner.requestPlay(secondVideo as unknown as HTMLMediaElement)
    secondVideo.emit('playing')
    await flush()
    assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)
    assert.equal(api.eventRequests.at(-1)?.session_id, 'lease-2')
    assert.deepEqual(api.receipts.at(-1), {
      state: 'playing',
      generation: 2,
      sequence: 1,
      event: 'playing',
      session_id: 'lease-2',
    })
  } finally {
    await owner.closeActive('closed')
  }
  assert.equal(timers.pendingCount(), 0)
})

test('destination selection fails closed if the browser silently reports another sink', async () => {
  const video = new FakeVideo()
  video.misreportSinkId = ''
  await assert.rejects(
    () => applyAudioDestination(video as unknown as HTMLVideoElement, 'sink:one'),
    /switched to "system default"/,
  )
  assert.equal(video.sinkId, '')
})

test('HLS failure classifier handles fatal, denied and processing errors but not transient ones', () => {
  assert.match(
    hlsFailureMessage({ fatal: true, details: 'manifestLoadError' }) ?? '',
    /manifestLoadError/,
  )
  for (const status of [401, 403, 404]) {
    assert.equal(
      hlsFailureMessage({ fatal: false, details: 'fragLoadError', response: { code: status } }),
      `HLS playback stopped: media request returned HTTP ${status}.`,
    )
  }
  assert.equal(
    hlsFailureMessage({ fatal: false, details: 'fragParsingError' }),
    'HLS playback stopped: fragParsingError',
  )
  assert.equal(
    hlsFailureMessage({ fatal: false, details: 'bufferStalledError', response: { code: 503 } }),
    null,
  )
  assert.equal(hlsFailureMessage({ fatal: false, details: 'fragLoadTimeOut' }), null)
})

test('real WASM admission refuses play when status_available is false and leaves explicit stop safe', async (t) => {
  const recorded = await loadRecordedRealIntentCore()
  if (!recorded) {
    t.skip('public/media-intent.wasm does not export admission_buffer/admit_playback_json')
    return
  }
  const timers = new FakeTimers()
  const api = createFakeApi()
  const owner = new BrowserPlaybackOwner({
    core: recorded.core,
    coreSource: 'wasm',
    ownerId: 'owner:real-no-status',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    statusAvailable: () => false,
    stopReachable: () => true,
  })
  try {
    await owner.openLease({
      offerId: 'offer:one', encoderId: 'direct', destinationId: 'default',
    })
    const video = new FakeVideo()
    owner.attachMedia(video as unknown as HTMLMediaElement)
    const dispatchedBefore = recorded.dispatched.length
    const play = await owner.requestPlay(video as unknown as HTMLMediaElement)
    assert.equal(play.accepted, false)
    assert.match(play.reason ?? '', /refused|admission/i)
    assert.equal(recorded.dispatched.length, dispatchedBefore)
    assert.equal(owner.getSnapshot().state, INTENT_STATE.READY)
    assert.equal(owner.getSnapshot().pending, null)
    assert.equal(video.paused, true)
    assert.equal(api.eventRequests.length, 0)

    const stop = owner.requestStop()
    assert.equal(stop.accepted, true)
    await owner.closeActive('closed')
    assert.equal(owner.hasActiveLease(), false)
    assert.equal(owner.getSnapshot().state, INTENT_STATE.UNKNOWN)
    assert.equal(api.eventRequests.at(-1)?.event, 'closed')
    assert.equal(video.paused, true)
    assert.equal(video.src, '')
  } finally {
    await owner.closeActive('closed')
  }
  assert.equal(timers.pendingCount(), 0)
})


test('real WASM requires operable Stop reachability and defers beforePlay effects until admitted', async (t) => {
  const recorded = await loadRecordedRealIntentCore()
  if (!recorded) {
    t.skip('public/media-intent.wasm does not export admission_buffer/admit_playback_json')
    return
  }
  const timers = new FakeTimers()
  const api = createFakeApi()
  let stopReady = false
  let beforePlayCalls = 0
  let beforePlaySawPending = false
  let beforePlaySawPaused = true
  const owner = new BrowserPlaybackOwner({
    core: recorded.core,
    coreSource: 'wasm',
    ownerId: 'owner:stop-race',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    statusAvailable: () => true,
    stopReachable: () => stopReady,
  })
  try {
    await owner.openLease({
      offerId: 'offer:one', encoderId: 'direct', destinationId: 'default',
    })
    const video = new FakeVideo()
    owner.attachMedia(video as unknown as HTMLMediaElement)
    const dispatchedBefore = recorded.dispatched.length
    const refused = await owner.requestPlay(video as unknown as HTMLMediaElement, {
      beforePlay: () => {
        beforePlayCalls += 1
        video.currentTime = 99
      },
    })
    assert.equal(refused.accepted, false)
    assert.match(refused.reason ?? '', /admission|refused/i)
    assert.equal(beforePlayCalls, 0)
    assert.equal(video.currentTime, 12.5)
    assert.equal(video.paused, true)
    assert.equal(recorded.dispatched.length, dispatchedBefore)
    assert.equal(api.eventRequests.length, 0)
    assert.equal(owner.getSnapshot().pending, null)

    stopReady = true
    const admitted = await owner.requestPlay(video as unknown as HTMLMediaElement, {
      beforePlay: () => {
        beforePlayCalls += 1
        beforePlaySawPending = owner.getSnapshot().pending === INTENT_OP.REQUEST_PLAY
        beforePlaySawPaused = video.paused
        video.currentTime = 30
      },
    })
    assert.equal(admitted.accepted, true)
    assert.equal(beforePlayCalls, 1)
    assert.equal(beforePlaySawPending, true)
    assert.equal(beforePlaySawPaused, true)
    assert.equal(video.currentTime, 30)
    assert.equal(video.paused, false)
    assert.deepEqual(recorded.dispatched.at(-1), {
      op: INTENT_OP.REQUEST_PLAY,
      generation: 1,
      sequence: 1,
      result: INTENT_OUTCOME.PENDING_ACTION,
      stateAfter: INTENT_STATE.READY,
    })
  } finally {
    await owner.closeActive('closed')
  }
  assert.equal(timers.pendingCount(), 0)
})

test('real WASM admission refuses pause and seek after status removal and keeps Stop safe', async (t) => {
  const recorded = await loadRecordedRealIntentCore()
  if (!recorded) {
    t.skip('public/media-intent.wasm does not export admission_buffer/admit_playback_json')
    return
  }
  const timers = new FakeTimers()
  const api = createFakeApi()
  let statusReady = true
  const owner = new BrowserPlaybackOwner({
    core: recorded.core,
    coreSource: 'wasm',
    ownerId: 'owner:status-removal',
    fetchImpl: api.fetchImpl,
    timers: timers.api,
    statusAvailable: () => statusReady,
    stopReachable: () => true,
  })
  try {
    await owner.openLease({
      offerId: 'offer:one', encoderId: 'direct', destinationId: 'default',
    })
    const video = new FakeVideo()
    owner.attachMedia(video as unknown as HTMLMediaElement)
    const play = await owner.requestPlay(video as unknown as HTMLMediaElement)
    assert.equal(play.accepted, true)
    video.emit('playing')
    await flush()
    assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)
    assert.equal(video.paused, false)

    statusReady = false
    const dispatchedBefore = recorded.dispatched.length
    const pause = owner.requestPause(video as unknown as HTMLMediaElement)
    assert.equal(pause.accepted, false)
    assert.equal(video.paused, false)
    assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)
    const seek = owner.requestSeek(video as unknown as HTMLMediaElement, 60)
    assert.equal(seek.accepted, false)
    assert.equal(video.currentTime, 12.5)
    assert.equal(recorded.dispatched.length, dispatchedBefore)
    assert.equal(owner.getSnapshot().state, INTENT_STATE.PLAYING)

    const stop = owner.requestStop()
    assert.equal(stop.accepted, true)
    await owner.closeActive('closed')
    assert.equal(owner.hasActiveLease(), false)
    assert.equal(owner.getSnapshot().state, INTENT_STATE.UNKNOWN)
    assert.equal(api.eventRequests.at(-1)?.event, 'closed')
    assert.equal(video.paused, true)
    assert.equal(video.src, '')
  } finally {
    await owner.closeActive('closed')
  }
  assert.equal(timers.pendingCount(), 0)
})
