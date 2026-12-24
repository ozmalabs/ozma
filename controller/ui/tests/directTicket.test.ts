import test from 'node:test'
import assert from 'node:assert/strict'
import {
  DIRECT_TICKET_RENEWAL_RATIO,
  MAX_DIRECT_TICKET_LIFETIME_MS,
  startDirectTicketRenewal,
  type DirectTicketRenewalTimers,
} from '../src/media/directTicket'

const flush = async (): Promise<void> => {
  for (let step = 0; step < 8; step += 1) {
    await new Promise<void>(resolve => setImmediate(resolve))
  }
}

function jsonResponse(data: unknown, status = 200): Response {
  return new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  })
}

class FakeTimers implements DirectTicketRenewalTimers {
  nowMs = 0
  private nextId = 1
  private tasks = new Map<number, { fn: () => void; at: number }>()

  setTimeout(fn: () => void, ms: number): number {
    const id = this.nextId++
    this.tasks.set(id, { fn, at: this.nowMs + ms })
    return id
  }

  clearTimeout(handle: unknown): void {
    this.tasks.delete(handle as number)
  }

  now(): number {
    return this.nowMs
  }

  tick(ms: number): void {
    const target = this.nowMs + ms
    for (let guard = 0; guard < 10_000; guard += 1) {
      let next: { id: number; fn: () => void; at: number } | null = null
      for (const [id, task] of this.tasks) {
        if (task.at <= target && (!next || task.at < next.at)) {
          next = { id, ...task }
        }
      }
      if (!next) break
      this.nowMs = next.at
      this.tasks.delete(next.id)
      next.fn()
    }
    this.nowMs = target
  }

  pendingCount(): number {
    return this.tasks.size
  }
}

interface Deferred<T> {
  promise: Promise<T>
  resolve: (value: T) => void
  reject: (error: unknown) => void
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void
  let reject!: (error: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

const OFFER = 'offer:one'
const TICKET_PATH = '/api/v1/media/offers/offer%3Aone/content-ticket'
const CONTENT_URL = '/api/v1/media/offers/offer%3Aone/content'

test('renews at 75% of the current lifetime with one in-flight POST and updates expiry', async () => {
  const timers = new FakeTimers()
  const calls: Array<{ url: string; init?: RequestInit }> = []
  const failures: string[] = []
  const first = deferred<Response>()
  let requestCount = 0

  const cleanup = startDirectTicketRenewal({
    offerId: OFFER,
    expiresIn: 100,
    active: () => true,
    onFailure: reason => failures.push(reason),
    timers,
    fetchImpl: (url, init) => {
      calls.push({ url, init })
      requestCount += 1
      if (requestCount === 1) return first.promise
      return new Promise<Response>(() => {})
    },
  })

  assert.equal(DIRECT_TICKET_RENEWAL_RATIO, 0.75)
  assert.equal(timers.pendingCount(), 1)
  timers.tick(74_999)
  await flush()
  assert.equal(calls.length, 0)

  timers.tick(1)
  await flush()
  assert.equal(calls.length, 1)
  assert.equal(calls[0].url, TICKET_PATH)
  assert.equal(calls[0].init?.method, 'POST')
  assert.equal(calls[0].init?.credentials, 'same-origin')
  assert.equal(calls[0].init?.redirect, 'error')
  assert.ok(calls[0].init?.signal instanceof AbortSignal)
  assert.equal(calls[0].init?.signal?.aborted, false)

  // While the response is pending no second renewal timer or request exists.
  timers.tick(1_000)
  await flush()
  assert.equal(calls.length, 1)

  first.resolve(jsonResponse({ content_url: CONTENT_URL, expires_in: 80 }))
  await flush()
  assert.equal(failures.length, 0)
  assert.equal(timers.pendingCount(), 1)
  assert.equal(timers.now(), 76_000)

  // The returned 80 second lifetime is anchored at the send time (75,000),
  // so the next renewal is due at 75,000 + 60,000, not from completion time.
  timers.tick(58_999)
  await flush()
  assert.equal(calls.length, 1)
  timers.tick(1)
  await flush()
  assert.equal(calls.length, 2)
  assert.equal(calls[1].url, TICKET_PATH)

  cleanup()
  assert.equal(calls[1].init?.signal?.aborted, true)
  assert.equal(timers.pendingCount(), 0)
  timers.tick(300_000)
  await flush()
  assert.equal(calls.length, 2)
  assert.equal(failures.length, 0)
})

test('denied, malformed, foreign and failed responses fail closed once and stop renewing', async () => {
  const cases: Array<{
    name: string
    respond: () => Promise<Response> | Response
    reason: RegExp
  }> = [
    {
      name: 'http-denied',
      respond: () => jsonResponse({ detail: 'unauthorized' }, 403),
      reason: /denied.*403/i,
    },
    {
      name: 'malformed-json',
      respond: () => new Response('{not json', { status: 200 }),
      reason: /malformed/i,
    },
    {
      name: 'missing-content-url',
      respond: () => jsonResponse({ expires_in: 300 }),
      reason: /malformed/i,
    },
    {
      name: 'missing-expiry',
      respond: () => jsonResponse({ content_url: CONTENT_URL }),
      reason: /malformed/i,
    },
    {
      name: 'zero-expiry',
      respond: () => jsonResponse({ content_url: CONTENT_URL, expires_in: 0 }),
      reason: /malformed/i,
    },
    {
      name: 'string-expiry',
      respond: () => jsonResponse({ content_url: CONTENT_URL, expires_in: '300' }),
      reason: /malformed/i,
    },
    {
      name: 'other-offer-url',
      respond: () => jsonResponse({
        content_url: '/api/v1/media/offers/offer%3Atwo/content',
        expires_in: 300,
      }),
      reason: /malformed.*URL/i,
    },
    {
      name: 'foreign-url',
      respond: () => jsonResponse({
        content_url: 'https://evil.example/api/v1/media/offers/offer%3Aone/content',
        expires_in: 300,
      }),
      reason: /malformed.*URL/i,
    },
    {
      name: 'query-trick',
      respond: () => jsonResponse({
        content_url: `${CONTENT_URL}?next=https://evil.example`,
        expires_in: 300,
      }),
      reason: /malformed.*URL/i,
    },
    {
      name: 'network-error',
      respond: () => Promise.reject(new Error('offline')),
      reason: /failed.*offline/i,
    },
  ]

  for (const fixture of cases) {
    const timers = new FakeTimers()
    const failures: string[] = []
    const calls: string[] = []
    const cleanup = startDirectTicketRenewal({
      offerId: OFFER,
      expiresIn: 100,
      active: () => true,
      onFailure: reason => failures.push(reason),
      timers,
      fetchImpl: async (url, init) => {
        calls.push(url)
        assert.equal(init?.method, 'POST')
        return await fixture.respond()
      },
    })

    timers.tick(75_000)
    await flush()
    assert.equal(calls.length, 1, fixture.name)
    assert.equal(failures.length, 1, fixture.name)
    assert.match(failures[0], fixture.reason, fixture.name)
    assert.equal(timers.pendingCount(), 0, fixture.name)

    timers.tick(300_000)
    await flush()
    cleanup()
    assert.equal(calls.length, 1, fixture.name)
    assert.equal(failures.length, 1, fixture.name)
  }
})

test('request timeout aborts before ticket expiry and reports failure once', async () => {
  const timers = new FakeTimers()
  const calls: Array<{ signal?: AbortSignal | null }> = []
  const failures: string[] = []
  const pending = deferred<Response>()

  const cleanup = startDirectTicketRenewal({
    offerId: OFFER,
    expiresIn: 100,
    active: () => true,
    onFailure: reason => failures.push(reason),
    timers,
    fetchImpl: async (_url, init) => {
      calls.push({ signal: init?.signal })
      return await pending.promise
    },
  })

  timers.tick(75_000)
  await flush()
  assert.equal(calls.length, 1)
  const signal = calls[0].signal
  assert.ok(signal)
  assert.equal(signal.aborted, false)

  // Timeout is 80% of the remaining 25 seconds = 20 seconds, before 100s expiry.
  timers.tick(19_999)
  await flush()
  assert.equal(signal.aborted, false)
  assert.equal(failures.length, 0)

  timers.tick(1)
  await flush()
  assert.equal(signal.aborted, true)
  assert.equal(failures.length, 1)
  assert.match(failures[0], /timed out.*before ticket expiry/i)
  assert.equal(timers.pendingCount(), 0)

  timers.tick(300_000)
  await flush()
  pending.resolve(jsonResponse({ content_url: CONTENT_URL, expires_in: 300 }))
  await flush()
  cleanup()
  assert.equal(calls.length, 1)
  assert.equal(failures.length, 1)
})

test('cleanup clears timers and aborts in-flight requests, ignoring late responses', async () => {
  {
    const timers = new FakeTimers()
    const failures: string[] = []
    const calls: Array<AbortSignal | null | undefined> = []
    const pending = deferred<Response>()
    const cleanup = startDirectTicketRenewal({
      offerId: OFFER,
      expiresIn: 100,
      active: () => true,
      onFailure: reason => failures.push(reason),
      timers,
      fetchImpl: (_url, init) => {
        calls.push(init?.signal)
        return pending.promise
      },
    })
    timers.tick(75_000)
    await flush()
    assert.equal(calls.length, 1)
    cleanup()
    assert.equal(calls[0]?.aborted, true)
    assert.equal(timers.pendingCount(), 0)
    // A response that ignores abort must not schedule timers or fail the media.
    pending.resolve(jsonResponse({ content_url: CONTENT_URL, expires_in: 300 }))
    await flush()
    timers.tick(300_000)
    await flush()
    cleanup()
    assert.equal(failures.length, 0)
    assert.equal(calls.length, 1)
    assert.equal(timers.pendingCount(), 0)
  }

  {
    const timers = new FakeTimers()
    const failures: string[] = []
    const calls: string[] = []
    const cleanup = startDirectTicketRenewal({
      offerId: OFFER,
      expiresIn: 100,
      active: () => true,
      onFailure: reason => failures.push(reason),
      timers,
      fetchImpl: async (url) => {
        calls.push(url)
        return jsonResponse({ content_url: CONTENT_URL, expires_in: 300 })
      },
    })
    cleanup()
    assert.equal(timers.pendingCount(), 0)
    timers.tick(1_000_000)
    await flush()
    assert.equal(calls.length, 0)
    assert.equal(failures.length, 0)
  }
})

test('stale owner changes ignore responses, errors and timers without clearing new media', async () => {
  // Owner changes while a request is in flight: response is ignored.
  {
    const timers = new FakeTimers()
    let isActive = true
    const failures: string[] = []
    const calls: string[] = []
    const pending = deferred<Response>()
    const cleanup = startDirectTicketRenewal({
      offerId: OFFER,
      expiresIn: 100,
      active: () => isActive,
      onFailure: reason => failures.push(reason),
      timers,
      fetchImpl: (url) => {
        calls.push(url)
        return pending.promise
      },
    })
    timers.tick(75_000)
    await flush()
    isActive = false
    pending.resolve(jsonResponse({ content_url: CONTENT_URL, expires_in: 300 }))
    await flush()
    timers.tick(1_000_000)
    await flush()
    cleanup()
    assert.equal(calls.length, 1)
    assert.equal(failures.length, 0)
    assert.equal(timers.pendingCount(), 0)
  }

  // Owner changes while a request is in flight: rejection is ignored.
  {
    const timers = new FakeTimers()
    let isActive = true
    const failures: string[] = []
    const pending = deferred<Response>()
    const cleanup = startDirectTicketRenewal({
      offerId: OFFER,
      expiresIn: 100,
      active: () => isActive,
      onFailure: reason => failures.push(reason),
      timers,
      fetchImpl: () => pending.promise,
    })
    timers.tick(75_000)
    await flush()
    isActive = false
    pending.reject(new Error('stale failure'))
    await flush()
    timers.tick(1_000_000)
    await flush()
    cleanup()
    assert.equal(failures.length, 0)
    assert.equal(timers.pendingCount(), 0)
  }

  // Owner changes before the renewal timer fires: no request is sent.
  {
    const timers = new FakeTimers()
    let isActive = true
    const failures: string[] = []
    const calls: string[] = []
    const cleanup = startDirectTicketRenewal({
      offerId: OFFER,
      expiresIn: 100,
      active: () => isActive,
      onFailure: reason => failures.push(reason),
      timers,
      fetchImpl: async (url) => {
        calls.push(url)
        return jsonResponse({ content_url: CONTENT_URL, expires_in: 100 })
      },
    })
    isActive = false
    timers.tick(1_000_000)
    await flush()
    cleanup()
    assert.equal(calls.length, 0)
    assert.equal(failures.length, 0)
    assert.equal(timers.pendingCount(), 0)
  }
})

test('a response completing at or after expiry fails closed as expired', async () => {
  const timers = new FakeTimers()
  const failures: string[] = []
  const pending = deferred<Response>()
  const signals: Array<AbortSignal | null | undefined> = []

  const cleanup = startDirectTicketRenewal({
    offerId: OFFER,
    expiresIn: 100,
    active: () => true,
    onFailure: reason => failures.push(reason),
    timers,
    fetchImpl: (_url, init) => {
      signals.push(init?.signal)
      return pending.promise
    },
  })

  timers.tick(75_000)
  await flush()
  // Simulate a response arriving at the old ticket's exact expiry deadline.
  timers.nowMs = 100_000
  pending.resolve(jsonResponse({ content_url: CONTENT_URL, expires_in: 300 }))
  await flush()

  assert.equal(failures.length, 1)
  assert.match(failures[0], /expired/i)
  assert.equal(signals[0]?.aborted, true)
  assert.equal(timers.pendingCount(), 0)
  cleanup()
  assert.equal(failures.length, 1)
})

test('delayed shorter replacements anchor TTL at send time and refuse consumed lifetimes', async () => {
  {
    const timers = new FakeTimers()
    const failures: string[] = []
    const calls: Array<{ url: string; signal?: AbortSignal | null }> = []
    const first = deferred<Response>()
    const cleanup = startDirectTicketRenewal({
      offerId: OFFER,
      expiresIn: 100,
      active: () => true,
      onFailure: reason => failures.push(reason),
      timers,
      fetchImpl: (url, init) => {
        calls.push({ url, signal: init?.signal })
        if (calls.length === 1) return first.promise
        return new Promise<Response>(() => {})
      },
    })

    timers.tick(75_000)
    await flush()
    assert.equal(calls.length, 1)
    // Response arrives 10 seconds after the request was sent.
    timers.tick(10_000)
    await flush()
    assert.equal(timers.now(), 85_000)
    first.resolve(jsonResponse({ content_url: CONTENT_URL, expires_in: 20 }))
    await flush()

    assert.equal(failures.length, 0)
    assert.equal(timers.pendingCount(), 1)
    // Replacement expires at 75,000 + 20,000 = 95,000 and renews at 90,000,
    // leaving only 5 seconds rather than 15 seconds from completion at 85,000.
    timers.tick(4_999)
    await flush()
    assert.equal(calls.length, 1)
    timers.tick(1)
    await flush()
    assert.equal(calls.length, 2)
    assert.equal(timers.now(), 90_000)
    cleanup()
    assert.equal(timers.pendingCount(), 0)
  }

  {
    const timers = new FakeTimers()
    const failures: string[] = []
    const calls: Array<AbortSignal | null | undefined> = []
    const pending = deferred<Response>()
    const cleanup = startDirectTicketRenewal({
      offerId: OFFER,
      expiresIn: 100,
      active: () => true,
      onFailure: reason => failures.push(reason),
      timers,
      fetchImpl: (_url, init) => {
        calls.push(init?.signal)
        return pending.promise
      },
    })

    timers.tick(75_000)
    await flush()
    timers.tick(10_000)
    await flush()
    assert.equal(timers.now(), 85_000)
    // 8 second replacement would have expired at 75,000 + 8,000 = 83,000,
    // before the response arrived at 85,000, even though the old ticket is valid.
    pending.resolve(jsonResponse({ content_url: CONTENT_URL, expires_in: 8 }))
    await flush()

    assert.equal(failures.length, 1)
    assert.match(failures[0], /expired.*consumed/i)
    assert.equal(calls[0]?.aborted, true)
    assert.equal(timers.pendingCount(), 0)
    timers.tick(300_000)
    await flush()
    cleanup()
    assert.equal(failures.length, 1)
  }
})

test('initial issuedAtMs anchors the first lifetime estimate to the original request start', async () => {
  {
    const timers = new FakeTimers()
    timers.nowMs = 5_000
    const failures: string[] = []
    const calls: string[] = []
    const cleanup = startDirectTicketRenewal({
      offerId: OFFER,
      expiresIn: 40,
      issuedAtMs: 0,
      active: () => true,
      onFailure: reason => failures.push(reason),
      timers,
      fetchImpl: async (url) => {
        calls.push(url)
        return jsonResponse({ content_url: CONTENT_URL, expires_in: 40 })
      },
    })
    // Expiry is 40,000 and 75% renewal is 30,000; current time is 5,000.
    timers.tick(24_999)
    await flush()
    assert.equal(calls.length, 0)
    timers.tick(1)
    await flush()
    assert.equal(calls.length, 1)
    assert.equal(failures.length, 0)
    cleanup()
  }

  {
    const timers = new FakeTimers()
    timers.nowMs = 20_000
    const failures: string[] = []
    let calls = 0
    const cleanup = startDirectTicketRenewal({
      offerId: OFFER,
      expiresIn: 10,
      issuedAtMs: 0,
      active: () => true,
      onFailure: reason => failures.push(reason),
      timers,
      fetchImpl: async () => {
        calls += 1
        return jsonResponse({ content_url: CONTENT_URL, expires_in: 10 })
      },
    })
    assert.equal(failures.length, 1)
    assert.match(failures[0], /expired/i)
    assert.equal(timers.pendingCount(), 0)
    cleanup()
    timers.tick(1_000_000)
    await flush()
    assert.equal(calls, 0)
  }

  {
    const timers = new FakeTimers()
    timers.nowMs = 1_000
    const failures: string[] = []
    const cleanup = startDirectTicketRenewal({
      offerId: OFFER,
      expiresIn: 10,
      issuedAtMs: 2_000,
      active: () => true,
      onFailure: reason => failures.push(reason),
      timers,
      fetchImpl: async () => jsonResponse({ content_url: CONTENT_URL, expires_in: 10 }),
    })
    assert.equal(failures.length, 1)
    assert.match(failures[0], /issue time.*malformed/i)
    assert.equal(timers.pendingCount(), 0)
    cleanup()
  }
})

test('ticket lifetimes are bounded below the setTimeout overflow limit', async () => {
  const oversizedSeconds = (MAX_DIRECT_TICKET_LIFETIME_MS + 1) / 1000
  {
    const timers = new FakeTimers()
    const failures: string[] = []
    let calls = 0
    const cleanup = startDirectTicketRenewal({
      offerId: OFFER,
      expiresIn: oversizedSeconds,
      active: () => true,
      onFailure: reason => failures.push(reason),
      timers,
      fetchImpl: async () => {
        calls += 1
        return jsonResponse({ content_url: CONTENT_URL, expires_in: 300 })
      },
    })
    assert.equal(failures.length, 1)
    assert.match(failures[0], /malformed/i)
    assert.equal(timers.pendingCount(), 0)
    cleanup()
    timers.tick(300_000)
    await flush()
    assert.equal(calls, 0)
  }

  {
    const timers = new FakeTimers()
    const failures: string[] = []
    const signals: Array<AbortSignal | null | undefined> = []
    const cleanup = startDirectTicketRenewal({
      offerId: OFFER,
      expiresIn: 100,
      active: () => true,
      onFailure: reason => failures.push(reason),
      timers,
      fetchImpl: async (_url, init) => {
        signals.push(init?.signal)
        return jsonResponse({ content_url: CONTENT_URL, expires_in: oversizedSeconds })
      },
    })
    timers.tick(75_000)
    await flush()
    assert.equal(failures.length, 1)
    assert.match(failures[0], /malformed.*expiry/i)
    assert.equal(signals[0]?.aborted, true)
    assert.equal(timers.pendingCount(), 0)
    cleanup()
  }

  {
    const timers = new FakeTimers()
    const failures: string[] = []
    const cleanup = startDirectTicketRenewal({
      offerId: OFFER,
      expiresIn: (MAX_DIRECT_TICKET_LIFETIME_MS - 1_000) / 1000,
      active: () => true,
      onFailure: reason => failures.push(reason),
      timers,
      fetchImpl: async () => jsonResponse({ content_url: CONTENT_URL, expires_in: 300 }),
    })
    assert.equal(failures.length, 0)
    assert.equal(timers.pendingCount(), 1)
    cleanup()
    assert.equal(timers.pendingCount(), 0)
  }
})

test('invalid initial offer identity or lifetime fails closed without scheduling', async () => {
  for (const fixture of [
    { offerId: '', expiresIn: 300, reason: /offer identity.*malformed/i },
    { offerId: OFFER, expiresIn: 0, reason: /expiry.*malformed/i },
    { offerId: OFFER, expiresIn: Number.NaN, reason: /expiry.*malformed/i },
  ]) {
    const timers = new FakeTimers()
    const failures: string[] = []
    let calls = 0
    const cleanup = startDirectTicketRenewal({
      offerId: fixture.offerId,
      expiresIn: fixture.expiresIn,
      active: () => true,
      onFailure: reason => failures.push(reason),
      timers,
      fetchImpl: async () => {
        calls += 1
        return jsonResponse({ content_url: CONTENT_URL, expires_in: 300 })
      },
    })
    assert.equal(failures.length, 1)
    assert.match(failures[0], fixture.reason)
    assert.equal(timers.pendingCount(), 0)
    cleanup()
    timers.tick(1_000_000)
    await flush()
    assert.equal(calls, 0)
  }
})
