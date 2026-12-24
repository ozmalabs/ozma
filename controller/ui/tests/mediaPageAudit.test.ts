import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'

test('media page disables native video controls bypass and exposes a connected playback status surface', () => {
  const source = readFileSync(resolve(process.cwd(), 'src/pages/MediaPage.tsx'), 'utf8')
  const videoTags = [...source.matchAll(/<video\b[^>]*>/g)].map(match => match[0])
  const videoTag = videoTags.at(-1) ?? ''
  assert.ok(videoTag.includes('ref={videoRef}'))
  assert.ok(videoTag.includes('playsInline'))
  assert.equal(/\bcontrols\b/.test(videoTag), false)
  assert.match(source, /ref=\{playbackStatusRef\}[\s\S]*?role="status"[\s\S]*?aria-live="polite"/)
  assert.match(source, /statusAvailable:\s*\(\)\s*=>/)
  assert.match(source, /stopReachable:\s*\(\)\s*=>/)
  assert.match(source, /ref=\{playbackStopButtonRef\}/)
  const stopButton = source.match(/ref=\{playbackStopButtonRef\}[\s\S]*?<\/button>/)?.[0] ?? ''
  assert.ok(stopButton.includes('disabled={!binding}'))
  assert.equal(/disabled=\{[^}]*\bbusy\b/.test(stopButton), false)
  // Initial resume seek and HLS load start only inside beforePlay after admission.
  assert.match(source, /beforePlay:\s*\(\)\s*=>/)
  const manifestSection = source.slice(
    source.indexOf('hls.on(HlsRuntime.Events.MANIFEST_PARSED,'),
    source.indexOf('hls.loadSource(masterUrl.href)'),
  )
  assert.match(manifestSection, /playbackPositionSeconds > 0\) video\.currentTime/)
  assert.match(manifestSection, /hls\.startLoad\(playbackPositionSeconds\)/)
  // Native media events must not synthesize gate-free seek/pause requests.
  assert.equal(/synthesizeSeekRequest/.test(source), false)
  // Direct ticket renewal is wired with conservative issue time and cleanup.
  assert.match(source, /startDirectTicketRenewal\(/)
  assert.match(source, /issuedAtMs:\s*ticketIssuedAtMs/)
  assert.match(source, /clearDirectTicketRenewal\(\)/)
})
