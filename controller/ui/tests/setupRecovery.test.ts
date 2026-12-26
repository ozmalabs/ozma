import test from 'node:test'
import assert from 'node:assert/strict'
import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server.browser'
import { readRecovery, SetupRecovery } from '../src/pages/SetupRecovery'

function render(expired: boolean, canRetry: boolean, retry = true) {
  return renderToStaticMarkup(createElement(SetupRecovery, {
    recovery: { target: 'Desk', expires: 60000, retry }, expired, canRetry,
    onRetry: assert.fail, onResolve: assert.fail,
  }))
}

test('only an unchanged live preview can offer one explicit retry', () => {
  const live = render(false, true)
  assert.match(live, /role="alert"/)
  assert.match(live, /Desk/)
  assert.match(live, /Retry same plan/)
  assert.match(live, /this can submit it/)
  assert.doesNotMatch(live, /I verified/)
  assert.doesNotMatch(render(false, false), /<button/)
  assert.doesNotMatch(render(false, true, false), /<button/)
})

test('expiry offers reconciliation only, never infers refusal or approval', () => {
  const expired = render(true, true)
  assert.match(expired, /may already exist/)
  assert.match(expired, /Preview expiry does not cancel a request/)
  assert.match(expired, /Review access on this computer/)
  assert.match(expired, /deny it if pending, choose “Deny” and check for “Request denied\.”/)
  assert.match(expired, /An empty list does not rule out an active session/)
  assert.match(expired, /If Setup shows the matching session, choose “End session” there and confirm it ended/)
  assert.match(expired, /Clearing it does not send or cancel a request/)
  assert.match(expired, /I verified the request is resolved/)
  assert.equal(expired.match(/<button\b/g)?.length, 1)
  assert.doesNotMatch(expired, /Retry same plan/)
})

test('a tab restore can recover only the warning, never retry authority', () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage')
  try {
    let raw = JSON.stringify({ target: 'Desk', expires: 123, retry: true, plan: {}, session: {} })
    Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, value: { getItem: () => raw } })
    assert.deepEqual(readRecovery(), { target: 'Desk', expires: 123 })
    raw = '{'
    assert.equal(readRecovery()?.expires, Infinity)
  } finally {
    if (original) Object.defineProperty(globalThis, 'sessionStorage', original)
    else Reflect.deleteProperty(globalThis, 'sessionStorage')
  }
})
