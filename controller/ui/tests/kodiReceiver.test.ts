import test from 'node:test'
import assert from 'node:assert/strict'
import {
  ManagedKodiReceiverClient,
  RECEIVER_CONTROL_PATH,
  RECEIVER_INFO_PATH,
  RECEIVER_PLAY_PATH,
  kodiReceiverObservation,
  parseKodiReceiverInfo,
  parseKodiReceiverSnapshot,
  type KodiReceiverSnapshot,
  type KodiReceiverTimers,
} from '../src/media/kodiReceiver'

const flush = async (): Promise<void> => {
  for (let step = 0; step < 6; step += 1) {
    await new Promise<void>(resolve => setImmediate(resolve))
  }
}

function jsonResponse(data: unknown, status = 200): Response {
  return new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  })
}

function fixtureSnapshot(overrides: Partial<KodiReceiverSnapshot> = {}): KodiReceiverSnapshot {
  return {
    session_id: 'lease-1',
    generation: 1,
    owner_id: 'receiver:kodi-lounge',
    device_id: 'kodi-lounge',
    offer_id: 'offer:one',
    encoder_id: 'direct',
    destination_id: 'kodi:kodi-lounge',
    state: 'playing',
    active: true,
    feedback_available: true,
    confirmed: true,
    player_id: 7,
    media_type: 'movie',
    provider_item_id: 'item-7',
    position_ms: 12_000,
    speed: 1,
    ...overrides,
  }
}

class FakeTimers {
  nowMs = 0
  private nextId = 1
  private tasks = new Map<number, { fn: () => void; at: number; interval: number }>()

  readonly api: KodiReceiverTimers = {
    setInterval: (fn, ms) => {
      const id = this.nextId++
      this.tasks.set(id, { fn, at: this.nowMs + ms, interval: ms })
      return id
    },
    clearInterval: id => { this.tasks.delete(id as number) },
  }

  tick(ms: number): void {
    const target = this.nowMs + ms
    for (let guard = 0; guard < 10_000; guard += 1) {
      let due: { id: number; fn: () => void; at: number; interval: number } | null = null
      for (const [id, task] of this.tasks) {
        if (task.at <= target && (!due || task.at < due.at)) {
          due = { id, ...task }
        }
      }
      if (!due) break
      this.nowMs = due.at
      const task = this.tasks.get(due.id)
      if (task) task.at += task.interval
      due.fn()
    }
    this.nowMs = target
  }

  pendingCount(): number {
    return this.tasks.size
  }
}

interface ReceiverCall {
  url: string
  method: string
  body: any
  contentType: string | null
}

function createFakeReceiverApi() {
  let sessionCounter = 0
  let current: KodiReceiverSnapshot | null = null
  const calls: ReceiverCall[] = []
  const api = {
    calls,
    infoOverride: null as null | (() => Response | Promise<Response>),
    playOverride: null as null | ((
      body: any,
      callIndex: number,
    ) => Response | Promise<Response> | undefined),
    controlOverride: null as null | ((
      body: any,
      callIndex: number,
    ) => Response | Promise<Response> | undefined),
    callsFor(path: string) {
      return calls.filter(call => call.url === path)
    },
    async fetchImpl(input: string, init?: RequestInit): Promise<Response> {
      const url = String(input)
      const method = init?.method ?? 'GET'
      const body = init?.body ? JSON.parse(String(init.body)) : null
      calls.push({
        url,
        method,
        body,
        contentType: new Headers(init?.headers).get('content-type'),
      })
      if (url === RECEIVER_INFO_PATH) {
        if (api.infoOverride) return await api.infoOverride()
        return jsonResponse({ device_id: 'kodi-lounge', target: 'lounge' })
      }
      if (url === RECEIVER_PLAY_PATH) {
        if (api.playOverride) {
          const overridden = await api.playOverride(body, calls.length - 1)
          if (overridden) return overridden
        }
        sessionCounter += 1
        current = fixtureSnapshot({
          session_id: `lease-${sessionCounter}`,
          generation: sessionCounter,
          offer_id: body.offer_id,
        })
        return jsonResponse(current)
      }
      if (url === RECEIVER_CONTROL_PATH) {
        if (api.controlOverride) {
          const overridden = await api.controlOverride(body, calls.length - 1)
          if (overridden) return overridden
        }
        if (
          !current
          || body.session_id !== current.session_id
          || body.generation !== current.generation
        ) {
          return jsonResponse({
            detail: {
              code: 'media_receiver_stale_control',
              message: 'Playback owner session is stale',
            },
          }, 409)
        }
        if (body.action === 'stop') {
          current = {
            ...current,
            state: 'stopped',
            active: false,
            feedback_available: false,
            confirmed: true,
            player_id: null,
            media_type: null,
            provider_item_id: null,
            position_ms: null,
            speed: null,
          }
        } else if (body.action === 'pause') {
          current = { ...current, state: 'paused', speed: 0, confirmed: true, feedback_available: true }
        } else if (body.action === 'resume') {
          current = { ...current, state: 'playing', speed: 1, confirmed: true, feedback_available: true }
        } else if (body.action === 'seek') {
          current = {
            ...current,
            position_ms: body.position_seconds * 1000,
            confirmed: true,
            feedback_available: true,
          }
        }
        return jsonResponse(current)
      }
      return jsonResponse({ detail: 'not found' }, 404)
    },
  }
  return api
}

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>(res => { resolve = res })
  return { promise, resolve }
}

test('receiver discovery hides on 404 and otherwise sends only the info GET', async () => {
  const api = createFakeReceiverApi()
  const timers = new FakeTimers()
  const client = new ManagedKodiReceiverClient({
    fetchImpl: api.fetchImpl,
    timers: timers.api,
  })
  assert.equal(client.getState().infoStatus, 'idle')
  const info = await client.discover()
  assert.deepEqual(info, { device_id: 'kodi-lounge', target: 'lounge' })
  assert.deepEqual(api.calls, [{
    url: RECEIVER_INFO_PATH,
    method: 'GET',
    body: null,
    contentType: null,
  }])
  assert.equal(client.getState().infoStatus, 'available')
  assert.equal(client.getState().canPlay, true)
  assert.equal(api.callsFor(RECEIVER_PLAY_PATH).length, 0)
  assert.equal(api.callsFor(RECEIVER_CONTROL_PATH).length, 0)
  assert.equal(timers.pendingCount(), 0)
  client.dispose()

  const hiddenApi = createFakeReceiverApi()
  hiddenApi.infoOverride = () => jsonResponse({ detail: 'Not Found' }, 404)
  const hiddenClient = new ManagedKodiReceiverClient({
    fetchImpl: hiddenApi.fetchImpl,
    timers,
  })
  assert.equal(await hiddenClient.discover(), null)
  assert.equal(hiddenClient.getState().infoStatus, 'hidden')
  assert.equal(hiddenClient.getState().info, null)
  assert.equal(hiddenApi.calls.length, 1)
  assert.equal(hiddenApi.calls[0].method, 'GET')
  hiddenClient.dispose()
})

test('explicit receiver play sends one named-offer request and refuses local or duplicate play', async () => {
  const api = createFakeReceiverApi()
  const timers = new FakeTimers()
  const client = new ManagedKodiReceiverClient({
    fetchImpl: api.fetchImpl,
    timers: timers.api,
  })
  await client.discover()

  // Local playback active: refuse without a POST.
  assert.equal(await client.play('offer:one', { localActive: true }), null)
  assert.equal(api.callsFor(RECEIVER_PLAY_PATH).length, 0)
  assert.match(client.getState().error ?? '', /Local playback is active/)
  assert.equal(client.getState().remoteBound, false)

  const played = await client.play('offer:one')
  assert.ok(played)
  const playCalls = api.callsFor(RECEIVER_PLAY_PATH)
  assert.equal(playCalls.length, 1)
  assert.equal(playCalls[0].method, 'POST')
  assert.equal(playCalls[0].contentType, 'application/json')
  assert.deepEqual(playCalls[0].body, { offer_id: 'offer:one' })

  const state = client.getState()
  assert.equal(state.remoteBound, true)
  assert.equal(state.bound?.sessionId, 'lease-1')
  assert.equal(state.bound?.generation, 1)
  assert.equal(state.canPlay, false)
  assert.equal(state.canEffect, true)
  assert.equal(state.canObserve, true)
  assert.equal(state.heartbeatActive, true)
  assert.equal(timers.pendingCount(), 1)
  assert.deepEqual(state.observation, {
    state: 'playing',
    positionMs: 12_000,
    speed: 1,
    playerId: 7,
  })

  // A second explicit play while the receiver is bound is refused locally.
  assert.equal(await client.play('offer:two'), null)
  assert.equal(api.callsFor(RECEIVER_PLAY_PATH).length, 1)
  assert.match(client.getState().error ?? '', /already has an active/)
  client.dispose()
  assert.equal(timers.pendingCount(), 0)
})

test('receiver controls send exact action bodies, show only confirmed feedback, and stop clears heartbeat', async () => {
  const api = createFakeReceiverApi()
  const timers = new FakeTimers()
  const client = new ManagedKodiReceiverClient({
    fetchImpl: api.fetchImpl,
    timers: timers.api,
  })
  await client.discover()
  await client.play('offer:one')
  const handle = { session_id: 'lease-1', generation: 1 }

  await client.control('pause')
  assert.ok(client.getState().observation?.state === 'paused')
  assert.equal(client.getState().observation?.speed, 0)

  await client.control('resume')
  assert.ok(client.getState().observation?.state === 'playing')

  await client.control('seek', { positionSeconds: 42 })
  assert.equal(client.getState().observation?.positionMs, 42_000)
  assert.ok(client.getState().observation?.state === 'playing')

  // Invalid seek/extra position bodies are refused locally without sending.
  const controlCount = api.callsFor(RECEIVER_CONTROL_PATH).length
  assert.equal(await client.control('seek', { positionSeconds: -1 }), null)
  assert.equal(await client.control('seek', { positionSeconds: 1.5 }), null)
  assert.equal(await client.control('pause', { positionSeconds: 3 }), null)
  assert.equal(api.callsFor(RECEIVER_CONTROL_PATH).length, controlCount)

  await client.control('observe')
  const controlBodies = api.callsFor(RECEIVER_CONTROL_PATH).map(call => call.body)
  assert.deepEqual(controlBodies, [
    { ...handle, action: 'pause' },
    { ...handle, action: 'resume' },
    { ...handle, action: 'seek', position_seconds: 42 },
    { ...handle, action: 'observe' },
  ])
  assert.ok(controlBodies.every(body => body.action !== 'heartbeat'))

  await client.control('stop')
  const stopped = client.getState()
  assert.equal(stopped.observation, null)
  assert.equal(stopped.confirmedStopped, true)
  assert.equal(stopped.bound, null)
  assert.equal(stopped.remoteBound, false)
  assert.equal(stopped.canEffect, false)
  assert.equal(stopped.canObserve, false)
  assert.equal(stopped.canPlay, true)
  assert.equal(stopped.heartbeatActive, false)
  assert.equal(timers.pendingCount(), 0)

  // Controls are disabled once the terminal session is cleared.
  const afterStopCount = api.callsFor(RECEIVER_CONTROL_PATH).length
  assert.equal(await client.control('pause'), null)
  assert.equal(await client.control('observe'), null)
  assert.equal(api.callsFor(RECEIVER_CONTROL_PATH).length, afterStopCount)
  client.dispose()
})

test('only confirmed receiver feedback is displayable', () => {
  assert.equal(kodiReceiverObservation(null), null)
  assert.equal(kodiReceiverObservation(fixtureSnapshot({ confirmed: false })), null)
  assert.equal(kodiReceiverObservation(fixtureSnapshot({ feedback_available: false })), null)
  assert.deepEqual(
    kodiReceiverObservation(fixtureSnapshot({
      state: 'paused', position_ms: 5000, speed: 0, player_id: 3,
    })),
    { state: 'paused', positionMs: 5000, speed: 0, playerId: 3 },
  )
  assert.equal(parseKodiReceiverSnapshot({ ...fixtureSnapshot(), generation: true }), null)
  assert.equal(parseKodiReceiverSnapshot({ ...fixtureSnapshot(), active: 'yes' }), null)
  assert.equal(parseKodiReceiverInfo({ device_id: '', target: 'lounge' }), null)
  assert.deepEqual(
    parseKodiReceiverInfo({ device_id: 'kodi-lounge', target: 'lounge' }),
    { device_id: 'kodi-lounge', target: 'lounge' },
  )
})

test('heartbeat runs every 20 seconds for the same session and stops on stop/dispose/new session', async () => {
  const api = createFakeReceiverApi()
  const timers = new FakeTimers()
  const client = new ManagedKodiReceiverClient({
    fetchImpl: api.fetchImpl,
    timers: timers.api,
  })
  await client.discover()
  await client.play('offer:one')

  timers.tick(19_999)
  await flush()
  assert.equal(api.callsFor(RECEIVER_CONTROL_PATH).length, 0)

  timers.tick(1)
  await flush()
  let heartbeats = api.callsFor(RECEIVER_CONTROL_PATH).filter(call => call.body.action === 'heartbeat')
  assert.equal(heartbeats.length, 1)
  assert.deepEqual(heartbeats[0].body, {
    session_id: 'lease-1',
    generation: 1,
    action: 'heartbeat',
  })
  assert.equal(client.getState().observation?.state, 'playing')

  timers.tick(20_000)
  await flush()
  heartbeats = api.callsFor(RECEIVER_CONTROL_PATH).filter(call => call.body.action === 'heartbeat')
  assert.equal(heartbeats.length, 2)
  assert.ok(heartbeats.every(call => (
    call.body.session_id === 'lease-1' && call.body.generation === 1
  )))

  await client.control('stop')
  assert.equal(timers.pendingCount(), 0)
  const callsAtStop = api.calls.length
  timers.tick(120_000)
  await flush()
  assert.equal(api.calls.length, callsAtStop)

  // A new explicit remote play gets its own heartbeat session.
  await client.play('offer:one')
  timers.tick(20_000)
  await flush()
  heartbeats = api.callsFor(RECEIVER_CONTROL_PATH).filter(call => call.body.action === 'heartbeat')
  assert.equal(heartbeats.length, 3)
  assert.deepEqual(heartbeats.at(-1)?.body, {
    session_id: 'lease-2',
    generation: 2,
    action: 'heartbeat',
  })
  client.dispose()
  assert.equal(timers.pendingCount(), 0)
  const callsAtDispose = api.calls.length
  timers.tick(120_000)
  await flush()
  assert.equal(api.calls.length, callsAtDispose)
})

test('ambiguous play outcome is never retried automatically and blocks parallel play', async () => {
  const api = createFakeReceiverApi()
  const timers = new FakeTimers()
  api.playOverride = () => jsonResponse({
    detail: {
      code: 'media_receiver_outcome_unknown',
      message: 'Kodi may have started playback; independent confirmation is required',
    },
  }, 504)
  const client = new ManagedKodiReceiverClient({
    fetchImpl: api.fetchImpl,
    timers: timers.api,
  })
  await client.discover()
  assert.equal(await client.play('offer:one'), null)
  await flush()
  assert.equal(api.callsFor(RECEIVER_PLAY_PATH).length, 1)
  const state = client.getState()
  assert.equal(state.playOutcomeUnknown, true)
  assert.equal(state.outcomeUnknown, true)
  assert.equal(state.remoteBound, true)
  assert.equal(state.canPlay, false)
  assert.equal(state.canEffect, false)
  assert.equal(state.canObserve, false)
  assert.equal(state.heartbeatActive, false)
  assert.equal(timers.pendingCount(), 0)
  assert.match(state.error ?? '', /Do not retry automatically/)

  // Explicit repeat is refused locally: one effect attempt only, no automatic
  // reconciliation or replay.
  assert.equal(await client.play('offer:one'), null)
  timers.tick(120_000)
  await flush()
  assert.equal(api.callsFor(RECEIVER_PLAY_PATH).length, 1)
  assert.equal(api.callsFor(RECEIVER_CONTROL_PATH).length, 0)
  client.dispose()
})

test('ambiguous control disables effects, never retries, and explicit observe reconciles confirmed feedback', async () => {
  const api = createFakeReceiverApi()
  const timers = new FakeTimers()
  const client = new ManagedKodiReceiverClient({
    fetchImpl: api.fetchImpl,
    timers: timers.api,
  })
  await client.discover()
  await client.play('offer:one')

  api.controlOverride = body => {
    if (body.action === 'pause') {
      return jsonResponse({
        detail: {
          code: 'media_receiver_outcome_unknown',
          message: 'Kodi may have applied the control; independent confirmation is required',
        },
      }, 504)
    }
    return undefined
  }
  assert.equal(await client.control('pause'), null)
  assert.equal(api.callsFor(RECEIVER_CONTROL_PATH).filter(call => call.body.action === 'pause').length, 1)
  let state = client.getState()
  assert.equal(state.ambiguousEffect, true)
  assert.equal(state.outcomeUnknown, true)
  assert.equal(state.canEffect, false)
  assert.equal(state.canObserve, true)
  assert.equal(state.bound?.sessionId, 'lease-1')
  assert.equal(state.heartbeatActive, true)

  // Effect actions are refused locally after the ambiguous outcome.
  for (const action of ['pause', 'resume', 'stop'] as const) {
    assert.equal(await client.control(action), null)
  }
  assert.equal(await client.control('seek', { positionSeconds: 10 }), null)
  assert.equal(api.callsFor(RECEIVER_CONTROL_PATH).filter(call => call.body.action !== 'heartbeat').length, 1)

  // An unconfirmed observation must not be displayed or clear the ambiguity.
  api.controlOverride = body => {
    if (body.action === 'observe') {
      return jsonResponse(fixtureSnapshot({
        confirmed: false,
        feedback_available: false,
        state: 'playing',
        position_ms: 99_000,
        speed: 1,
      }))
    }
    return undefined
  }
  await client.control('observe')
  state = client.getState()
  assert.equal(state.observation, null)
  assert.equal(state.ambiguousEffect, true)
  assert.equal(state.canEffect, false)

  // Explicit confirmed observe restores current controls; it does not resend
  // the ambiguous effect.
  api.controlOverride = null
  await client.control('observe')
  state = client.getState()
  assert.equal(state.ambiguousEffect, false)
  assert.equal(state.canEffect, true)
  assert.equal(state.observation?.state, 'playing')
  assert.equal(
    api.callsFor(RECEIVER_CONTROL_PATH).filter(call => call.body.action === 'pause').length,
    1,
  )

  // Network failure on another effect is also ambiguous and never retried.
  api.controlOverride = body => {
    if (body.action === 'resume') return Promise.reject(new Error('network unavailable'))
    return undefined
  }
  assert.equal(await client.control('resume'), null)
  assert.equal(await client.control('resume'), null)
  assert.equal(api.callsFor(RECEIVER_CONTROL_PATH).filter(call => call.body.action === 'resume').length, 1)
  assert.equal(client.getState().ambiguousEffect, true)
  assert.equal(client.getState().observation?.state, 'playing')
  client.dispose()
})

test('stale control errors and mismatched snapshots disable controls and stop heartbeat', async () => {
  const api = createFakeReceiverApi()
  const timers = new FakeTimers()
  const client = new ManagedKodiReceiverClient({
    fetchImpl: api.fetchImpl,
    timers: timers.api,
  })
  await client.discover()
  await client.play('offer:one')
  api.controlOverride = body => {
    if (body.action === 'pause') {
      return jsonResponse({
        detail: {
          code: 'media_receiver_stale_control',
          message: 'Playback owner session is stale',
        },
      }, 409)
    }
    return undefined
  }
  assert.equal(await client.control('pause'), null)
  let state = client.getState()
  assert.equal(state.stale, true)
  assert.equal(state.bound, null)
  assert.equal(state.snapshot, null)
  assert.equal(state.observation, null)
  assert.equal(state.canEffect, false)
  assert.equal(state.canObserve, false)
  assert.equal(state.canPlay, true)
  assert.equal(state.heartbeatActive, false)
  assert.equal(timers.pendingCount(), 0)
  assert.match(state.error ?? '', /stale/)
  const staleCallCount = api.callsFor(RECEIVER_CONTROL_PATH).length
  assert.equal(await client.control('pause'), null)
  assert.equal(await client.control('observe'), null)
  assert.equal(api.callsFor(RECEIVER_CONTROL_PATH).length, staleCallCount)
  assert.equal(timers.pendingCount(), 0)

  // Explicit new play after a stale session creates a fresh generation.
  const rebound = await client.play('offer:one')
  assert.equal(rebound?.session_id, 'lease-2')
  assert.equal(rebound?.generation, 2)
  state = client.getState()
  assert.equal(state.stale, false)
  assert.equal(state.bound?.sessionId, 'lease-2')
  assert.equal(state.heartbeatActive, true)
  assert.equal(timers.pendingCount(), 1)
  client.dispose()

  // A snapshot for another generation is stale feedback: do not render it.
  const mismatchApi = createFakeReceiverApi()
  const mismatchTimers = new FakeTimers()
  const mismatchClient = new ManagedKodiReceiverClient({
    fetchImpl: mismatchApi.fetchImpl,
    timers: mismatchTimers.api,
  })
  await mismatchClient.discover()
  await mismatchClient.play('offer:one')
  mismatchApi.controlOverride = body => {
    if (body.action === 'observe') {
      return jsonResponse(fixtureSnapshot({
        session_id: 'lease-1',
        generation: 2,
        state: 'playing',
        position_ms: 77_000,
      }))
    }
    return undefined
  }
  assert.equal(await mismatchClient.control('observe'), null)
  state = mismatchClient.getState()
  assert.equal(state.stale, true)
  assert.equal(state.bound, null)
  assert.equal(state.snapshot, null)
  assert.equal(state.observation, null)
  assert.equal(state.canEffect, false)
  assert.equal(state.heartbeatActive, false)
  assert.equal(mismatchTimers.pendingCount(), 0)
  assert.match(state.error ?? '', /stale playback feedback/)
  mismatchClient.dispose()
})

test('late heartbeat response from an old session cannot stale or overwrite a new session', async () => {
  const api = createFakeReceiverApi()
  const timers = new FakeTimers()
  const oldHeartbeat = deferred<Response>()
  api.controlOverride = (body, callIndex) => {
    if (body.action === 'heartbeat' && body.session_id === 'lease-1') {
      return oldHeartbeat.promise
    }
    return undefined
  }
  const client = new ManagedKodiReceiverClient({
    fetchImpl: api.fetchImpl,
    timers: timers.api,
  })
  await client.discover()
  await client.play('offer:one')
  timers.tick(20_000)
  await flush()
  const heartbeatsBefore = api.callsFor(RECEIVER_CONTROL_PATH)
    .filter(call => call.body.action === 'heartbeat')
  assert.equal(heartbeatsBefore.length, 1)
  assert.equal(heartbeatsBefore[0].body.session_id, 'lease-1')

  await client.control('stop')
  assert.equal(client.getState().bound, null)
  assert.equal(timers.pendingCount(), 0)
  await client.play('offer:one')
  const reboundState = client.getState()
  assert.equal(reboundState.bound?.sessionId, 'lease-2')
  assert.equal(reboundState.bound?.generation, 2)
  assert.equal(reboundState.observation?.state, 'playing')
  assert.equal(timers.pendingCount(), 1)

  // Old session's heartbeat resolves late with a stale-session rejection. It
  // must not mark the replacement session stale or stop its heartbeat.
  oldHeartbeat.resolve(jsonResponse({
    detail: {
      code: 'media_receiver_stale_control',
      message: 'Playback owner session is stale',
    },
  }, 409))
  await flush()
  const afterLate = client.getState()
  assert.equal(afterLate.stale, false)
  assert.equal(afterLate.error, null)
  assert.equal(afterLate.bound?.sessionId, 'lease-2')
  assert.equal(afterLate.observation?.state, 'playing')
  assert.equal(afterLate.heartbeatActive, true)
  assert.equal(timers.pendingCount(), 1)

  timers.tick(20_000)
  await flush()
  const heartbeats = api.callsFor(RECEIVER_CONTROL_PATH)
    .filter(call => call.body.action === 'heartbeat')
  assert.equal(heartbeats.length, 2)
  assert.deepEqual(heartbeats.at(-1)?.body, {
    session_id: 'lease-2',
    generation: 2,
    action: 'heartbeat',
  })
  client.dispose()
})
