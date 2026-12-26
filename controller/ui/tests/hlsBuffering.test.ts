import assert from 'node:assert/strict'
import test from 'node:test'
import { observeHlsBuffering } from '../src/media/hlsBuffering'

function fixture() {
  const video = Object.assign(new EventTarget(), {
    paused: false, ended: false, error: null as null | Error, readyState: 2, HAVE_FUTURE_DATA: 3,
  })
  const updates: boolean[] = []
  const detach = observeHlsBuffering(video as unknown as HTMLVideoElement, value => updates.push(value))
  const emit = (event: string) => video.dispatchEvent(new Event(event))
  return { video, updates, detach, emit }
}

test('HLS waiting feedback clears on recovery, pause, failure and teardown', () => {
  for (const event of ['playing', 'pause', 'ended', 'error', 'emptied']) {
    const { updates, detach, emit } = fixture()
    emit('waiting')
    emit(event)
    detach()
    emit('waiting')
    assert.deepEqual(updates, [true, false])
  }
})

test('paused, terminal and already buffered elements do not show pending buffering', () => {
  for (const condition of [{ paused: true }, { ended: true }, { error: Error() }, { readyState: 3 }]) {
    const { video, updates, emit, detach } = fixture()
    Object.assign(video, condition)
    emit('waiting')
    detach()
    assert.deepEqual(updates, [false])
  }
})
