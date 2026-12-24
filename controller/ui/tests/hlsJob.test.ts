import test from 'node:test'
import assert from 'node:assert/strict'
import {
  HLS_JOB_BACKOFF_FACTOR,
  isHlsJobAbortError,
  parseHlsJobAccepted,
  parseHlsSessionResponse,
  prepareHlsSession,
  validateHlsJobStatusPath,
} from '../src/media/hlsJob'

function jsonResponse(data: unknown, status: number): Response {
  return new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  })
}

const SESSION = {
  session_id: 'hls-session-1',
  master_url: '/api/v1/media/hls/hls-session-1/master.m3u8',
  expires_at: '2026-12-24T12:00:00Z',
  variants: [{ name: '360p', height: 360, playlist_url: '/ignored' }],
  audio_stream_index: 1,
  audio_language: 'jpn',
  subtitle_stream_index: 2,
  subtitle_language: 'eng',
  subtitle_kind: 'mov_text',
}

test('HLS POST sends Prefer respond-async and accepts legacy 200 and 201 sessions', async () => {
  for (const status of [200, 201]) {
    const calls: Array<{ path: string; init?: RequestInit }> = []
    const prepared = await prepareHlsSession({
      fetchImpl: async (path, init) => {
        calls.push({ path, init })
        return jsonResponse(SESSION, status)
      },
      postPath: '/api/v1/media/offers/offer%3Aone/hls',
      body: { audio_stream_index: 1, subtitle_stream_index: 2 },
      deadlineMs: 5_000,
    })
    assert.equal(prepared.usedAsyncJob, false)
    assert.equal(prepared.jobId, null)
    assert.equal(prepared.session.session_id, 'hls-session-1')
    assert.equal(calls.length, 1)
    assert.equal(calls[0].path, '/api/v1/media/offers/offer%3Aone/hls')
    assert.equal(calls[0].init?.method, 'POST')
    assert.equal((calls[0].init?.headers as Record<string, string>).Prefer, 'respond-async')
    assert.equal(calls[0].init?.redirect, 'error')
    assert.equal(calls[0].init?.credentials, 'same-origin')
    assert.deepEqual(JSON.parse(String(calls[0].init?.body)), {
      audio_stream_index: 1, subtitle_stream_index: 2,
    })
  }
})

test('202 job response polls only the exact same-origin job path until a 200 session', async () => {
  const calls: Array<{ path: string; init?: RequestInit }> = []
  const progress: string[] = []
  let polls = 0
  const prepared = await prepareHlsSession({
    fetchImpl: async (path, init) => {
      calls.push({ path, init })
      if (init?.method === 'POST') {
        return jsonResponse({
          job_id: 'job-42',
          status_url: '/api/v1/media/hls-jobs/job-42',
        }, 202)
      }
      polls += 1
      if (polls < 2) return jsonResponse({ status: 'pending' }, 202)
      return jsonResponse(SESSION, 200)
    },
    postPath: '/api/v1/media/offers/offer/hls',
    body: { audio_stream_index: 1, subtitle_stream_index: null },
    deadlineMs: 10_000,
    initialDelayMs: 0,
    maxDelayMs: 1,
    baseUrl: 'http://controller.local/ui/media',
    onProgress: message => progress.push(message),
  })
  assert.equal(prepared.usedAsyncJob, true)
  assert.equal(prepared.jobId, 'job-42')
  assert.equal(prepared.session.session_id, 'hls-session-1')
  assert.deepEqual(calls.map(call => [call.init?.method, call.path]), [
    ['POST', '/api/v1/media/offers/offer/hls'],
    ['GET', '/api/v1/media/hls-jobs/job-42'],
    ['GET', '/api/v1/media/hls-jobs/job-42'],
  ])
  for (const call of calls) {
    assert.equal(call.init?.credentials, 'same-origin')
    assert.equal(call.init?.redirect, 'error')
  }
  assert.equal((calls[0].init?.headers as Record<string, string>).Prefer, 'respond-async')
  assert.ok(progress.some(message => message.includes('Preparing HLS stream')))
  assert.ok(progress.some(message => message.includes('poll 2')))
  // Only one submit is ever issued despite multiple polls.
  assert.equal(calls.filter(call => call.init?.method === 'POST').length, 1)
})

test('HLS job status URL validation rejects foreign origins, paths, credentials and tricks', () => {
  const base = 'https://controller.example/ui/media'
  assert.equal(
    validateHlsJobStatusPath('/api/v1/media/hls-jobs/job-1', 'job-1', base),
    '/api/v1/media/hls-jobs/job-1',
  )
  assert.equal(
    validateHlsJobStatusPath('https://controller.example/api/v1/media/hls-jobs/job-1', 'job-1', base),
    '/api/v1/media/hls-jobs/job-1',
  )
  for (const bad of [
    'https://evil.example/api/v1/media/hls-jobs/job-1',
    '//evil.example/api/v1/media/hls-jobs/job-1',
    '/api/v1/media/hls-jobs/job-2',
    '/api/v1/media/hls-jobs/job-1?next=https://evil.example',
    '/api/v1/media/hls-jobs/job-1#fragment',
    '/api/v1/media/hls-jobs/../job-1',
    '/api/v1/media/hls-jobs/job%2D1',
    'https://user:pass@controller.example/api/v1/media/hls-jobs/job-1',
    ' /api/v1/media/hls-jobs/job-1',
  ]) {
    assert.equal(validateHlsJobStatusPath(bad, 'job-1', base), null, bad)
  }
  assert.equal(parseHlsJobAccepted({ job_id: 'job-1', status_url: '/api/v1/media/hls-jobs/job-1' })?.job_id, 'job-1')
  assert.equal(parseHlsJobAccepted({ job_id: '../job', status_url: '/api/v1/media/hls-jobs/..%2Fjob' }), null)
  assert.equal(parseHlsSessionResponse({ ...SESSION, variants: [{ name: 'x', height: -1 }] }), null)
})

test('unsafe 202 status_url fails closed with a clear error before any poll request', async () => {
  const calls: string[] = []
  await assert.rejects(
    () => prepareHlsSession({
      fetchImpl: async path => {
        calls.push(path)
        return jsonResponse({
          job_id: 'job-9',
          status_url: 'https://evil.example/api/v1/media/hls-jobs/job-9',
        }, 202)
      },
      postPath: '/api/v1/media/offers/offer/hls',
      body: {},
      baseUrl: 'https://controller.example/ui/media',
      deadlineMs: 1_000,
    }),
    /same-origin safety check/,
  )
  assert.deepEqual(calls, ['/api/v1/media/offers/offer/hls'])
})

test('polling is bounded by deadline and abort cancellation stops without retry', async () => {
  let posts = 0
  let gets = 0
  await assert.rejects(
    () => prepareHlsSession({
      fetchImpl: async (_path, init) => {
        if (init?.method === 'POST') {
          posts += 1
          return jsonResponse({ job_id: 'job-slow', status_url: '/api/v1/media/hls-jobs/job-slow' }, 202)
        }
        gets += 1
        return jsonResponse({ status: 'pending' }, 202)
      },
      postPath: '/api/v1/media/offers/offer/hls',
      body: {},
      deadlineMs: 15,
      initialDelayMs: 3,
      maxDelayMs: 6,
      baseUrl: 'http://controller.local/',
    }),
    /timed out/,
  )
  assert.equal(posts, 1)
  assert.ok(gets >= 1)
  assert.ok(gets <= 4)
  assert.ok(HLS_JOB_BACKOFF_FACTOR > 1)

  const controller = new AbortController()
  let abortPosts = 0
  let abortGets = 0
  await assert.rejects(
    () => prepareHlsSession({
      fetchImpl: async (_path, init) => {
        if (init?.method === 'POST') {
          abortPosts += 1
          return jsonResponse({ job_id: 'job-abort', status_url: '/api/v1/media/hls-jobs/job-abort' }, 202)
        }
        abortGets += 1
        controller.abort()
        return jsonResponse({ status: 'pending' }, 202)
      },
      postPath: '/api/v1/media/offers/offer/hls',
      body: {},
      signal: controller.signal,
      deadlineMs: 1_000,
      initialDelayMs: 0,
      baseUrl: 'http://controller.local/',
    }),
    error => isHlsJobAbortError(error),
  )
  assert.equal(abortPosts, 1)
  assert.equal(abortGets, 1)
})

test('non-success status responses expose a clear preparation error', async () => {
  await assert.rejects(
    () => prepareHlsSession({
      fetchImpl: async () => jsonResponse({ detail: 'Selected audio track is unavailable' }, 422),
      postPath: '/api/v1/media/offers/offer/hls',
      body: {},
      deadlineMs: 1_000,
    }),
    /HTTP 422.*Selected audio track is unavailable/,
  )
  await assert.rejects(
    () => prepareHlsSession({
      fetchImpl: async (_path, init) => (
        init?.method === 'POST'
          ? jsonResponse({ job_id: 'job-fail', status_url: '/api/v1/media/hls-jobs/job-fail' }, 202)
          : jsonResponse({ detail: 'HLS package could not be prepared' }, 503)
      ),
      postPath: '/api/v1/media/offers/offer/hls',
      body: {},
      deadlineMs: 1_000,
      initialDelayMs: 0,
      baseUrl: 'http://controller.local/',
    }),
    /HTTP 503.*HLS package could not be prepared/,
  )
})
