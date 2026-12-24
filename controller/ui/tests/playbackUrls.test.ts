import test from 'node:test'
import assert from 'node:assert/strict'
import {
  encodePathSegment,
  validateDirectContentUrl,
  validateHlsSessionUrl,
} from '../src/media/playbackUrls'

const BASE = 'https://controller.example/ui/media'
const SESSION = '0123456789abcdef0123456789abcdef'

test('encodePathSegment matches controller quote(safe="") escaping', () => {
  assert.equal(encodePathSegment('offer:one'), 'offer%3Aone')
  assert.equal(encodePathSegment('offer!*()'), 'offer%21%2A%28%29')
  assert.equal(encodePathSegment('a/b c'), 'a%2Fb%20c')
})

test('HLS validation accepts same-origin master, variant and segment URLs', () => {
  const master = validateHlsSessionUrl(
    `/api/v1/media/hls/${SESSION}/master.m3u8`,
    SESSION,
    BASE,
  )
  assert.equal(master.origin, 'https://controller.example')
  assert.equal(master.pathname, `/api/v1/media/hls/${SESSION}/master.m3u8`)

  const variant = validateHlsSessionUrl(
    `https://controller.example/api/v1/media/hls/${SESSION}/720p/index.m3u8`,
    SESSION,
    BASE,
  )
  assert.equal(variant.href, `https://controller.example/api/v1/media/hls/${SESSION}/720p/index.m3u8`)

  const segment = validateHlsSessionUrl(
    `/api/v1/media/hls/${SESSION}/720p/segment_00001.ts`,
    SESSION,
    BASE,
  )
  assert.equal(segment.pathname, `/api/v1/media/hls/${SESSION}/720p/segment_00001.ts`)
})

test('HLS validation rejects foreign origins, other sessions and non-HTTP schemes', () => {
  const rejected = [
    `https://evil.example/api/v1/media/hls/${SESSION}/master.m3u8`,
    `//evil.example/api/v1/media/hls/${SESSION}/master.m3u8`,
    `/api/v1/media/hls/ffffffffffffffffffffffffffffffff/master.m3u8`,
    `/api/v1/media/hls/${SESSION}-other/master.m3u8`,
    `/api/v1/media/offers/offer-one/content`,
    `blob:https://controller.example/${SESSION}`,
    `data:text/plain,hello`,
    `https://user:pass@controller.example/api/v1/media/hls/${SESSION}/master.m3u8`,
    `https://controller.example/api/v1/media/hls/${SESSION}/master.m3u8?token=1`,
    `https://controller.example/api/v1/media/hls/${SESSION}/master.m3u8#fragment`,
    `https://controller.example:8443/api/v1/media/hls/${SESSION}/master.m3u8`,
  ]
  for (const url of rejected) {
    assert.throws(
      () => validateHlsSessionUrl(url, SESSION, BASE),
      /same-origin|selected session prefix|HTTP\(S\)|credentials|query or fragment/,
      url,
    )
  }
})

test('HLS validation rejects traversal and unsafe path references', () => {
  const rejected = [
    `/api/v1/media/hls/${SESSION}/../other/master.m3u8`,
    `/api/v1/media/hls/${SESSION}/720p/../../other/master.m3u8`,
    `/api/v1/media/hls/${SESSION}/%2e%2e/master.m3u8`,
    `/api/v1/media/hls/${SESSION}/%2E%2E/other.ts`,
    `/api/v1/media/hls/${SESSION}/720p/%2f%2e%2e%2fother.ts`,
    `/api/v1/media/hls/${SESSION}/720p/%5c..%5cother.ts`,
    `/api/v1/media/hls/${SESSION}/720p/%252e%252e/other.ts`,
    `/api/v1/media/hls/${SESSION}/720p\\..\\other.ts`,
    `/api/v1/media/hls/${SESSION}/`,
    `/api/v1/media/hls/${SESSION}//master.m3u8`,
    `/api/v1/media/hls/${SESSION}/./master.m3u8`,
    `/api/v1/media/hls/${SESSION}/720p/%ZZ.ts`,
    `/api/v1/media/hls/${SESSION}/720p/segment_00001.ts `,
  ]
  for (const url of rejected) {
    assert.throws(
      () => validateHlsSessionUrl(url, SESSION, BASE),
      /session prefix|unsafe|missing|characters/,
      url,
    )
  }
})

test('direct content validation accepts only the exact selected offer endpoint', () => {
  const offerId = 'offer:one'
  const relative = validateDirectContentUrl(
    '/api/v1/media/offers/offer%3Aone/content',
    offerId,
    BASE,
  )
  assert.equal(relative.href, 'https://controller.example/api/v1/media/offers/offer%3Aone/content')
  const absolute = validateDirectContentUrl(
    'https://controller.example/api/v1/media/offers/offer%3Aone/content',
    offerId,
    BASE,
  )
  assert.equal(absolute.pathname, '/api/v1/media/offers/offer%3Aone/content')

  const escapedOffer = validateDirectContentUrl(
    '/api/v1/media/offers/offer%21one/content',
    'offer!one',
    BASE,
  )
  assert.equal(escapedOffer.pathname, '/api/v1/media/offers/offer%21one/content')
})

test('direct content validation rejects other offers, extra paths, traversal and foreign origins', () => {
  const offerId = 'offer:one'
  const rejected = [
    '/api/v1/media/offers/offer%3Atwo/content',
    '/api/v1/media/offers/offer%3Aone/content/',
    '/api/v1/media/offers/offer%3Aone/content/extra',
    '/api/v1/media/offers/offer%3Aone/',
    '/api/v1/media/offers/offer%3Aone',
    '/api/v1/media/offers/offer%3Aone/../offer%3Atwo/content',
    '/api/v1/media/offers/offer%3Aone/./content',
    '/api/v1/media/offers/offer%3Aone/%2e%2e/offer%3Atwo/content',
    '/api/v1/media/offers/offer%3Aone/content?x=1',
    '/api/v1/media/offers/offer%3Aone/content#frag',
    'https://evil.example/api/v1/media/offers/offer%3Aone/content',
    'https://controller.example:8443/api/v1/media/offers/offer%3Aone/content',
    'javascript:alert(1)',
    'https://user:pass@controller.example/api/v1/media/offers/offer%3Aone/content',
    '/api/v1/media/offers/offer%3Aone/content\\..\\other',
    ' /api/v1/media/offers/offer%3Aone/content',
  ]
  for (const url of rejected) {
    assert.throws(
      () => validateDirectContentUrl(url, offerId, BASE),
      /same-origin|content endpoint|HTTP\(S\)|credentials|query or fragment|unsafe characters|unsafe path reference|invalid/,
      url,
    )
  }
})

test('missing identities and malformed URLs fail closed', () => {
  assert.throws(() => validateHlsSessionUrl('/api/v1/media/hls//master.m3u8', '', BASE), /session identity/)
  assert.throws(() => validateDirectContentUrl('/api/v1/media/offers//content', '', BASE), /offer identity/)
  assert.throws(() => validateHlsSessionUrl('', SESSION, BASE), /missing/)
  assert.throws(() => validateDirectContentUrl('not a url', 'offer:one', BASE), /unsafe characters|invalid/)
  assert.throws(() => validateHlsSessionUrl('/api/v1/media/hls/x/master.m3u8', SESSION, 'not-a-base'), /base is invalid/)
})
