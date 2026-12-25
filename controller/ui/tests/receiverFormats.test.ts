import assert from 'node:assert/strict'
import test from 'node:test'
import { supportsAvcFile, supportsHlsOutput } from '../src/media/receiverFormats'

test('a generic MP4 answer does not qualify AVC playback', () => {
  assert.equal(supportsAvcFile(type => type === 'video/mp4', 'mp4a.40.2'), false)
  assert.equal(supportsAvcFile(type => !type.includes('mp4a'), 'mp4a.40.2'), false)
  assert.equal(supportsAvcFile(type => !type.includes('mp4a'), null), true)
  assert.equal(supportsAvcFile(type => type === 'video/mp4' || type.includes('64001E,mp4a.40.2'), 'mp4a.40.2'), true)
})

test('the HLS receiver needs AVC and only needs AAC if the source has audio', () => {
  assert.equal(supportsHlsOutput(type => /vp09|mp4a/.test(type), true), false)
  assert.equal(supportsHlsOutput(type => type.includes('avc1'), true), false)
  assert.equal(supportsHlsOutput(type => type.includes('avc1'), false), true)
  assert.equal(supportsHlsOutput(type => /avc1|mp4a/.test(type), true), true)
})
