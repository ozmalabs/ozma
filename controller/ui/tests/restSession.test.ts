// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
import assert from 'node:assert/strict'
import test from 'node:test'
import { createRequire } from 'node:module'
import { clearToken, getToken, setToken } from '../src/auth/tokenStorage'

// The ESM test bundle includes graphql-request's CommonJS stream dependency.
// Provide Node's require during module initialization in this test process only.
Object.defineProperty(globalThis, 'require', { configurable: true, value: createRequire(import.meta.url) })
const { apiFetch } = await import('../src/api/client')
Reflect.deleteProperty(globalThis, 'require')

for (const next of ['replacement', 'logout', 'unchanged']) {
  test(`REST 401 after ${next}: report the error and clear only the requesting credential`, async () => {
    const original = globalThis.fetch
    const redirects: string[] = []
    const location = { set href(path: string) { redirects.push(path) } }
    Object.defineProperty(globalThis, 'window', { configurable: true, value: { location } })
    try {
      setToken('synthetic-a')
      let release!: (response: Response) => void
      globalThis.fetch = (_path, init) => {
        assert.equal(new Headers(init?.headers).get('Authorization'), 'Bearer synthetic-a')
        return new Promise<Response>(resolve => { release = resolve })
      }
      const pending = apiFetch('/api/v1/media/progress')
      if (next !== 'unchanged') clearToken()
      if (next === 'replacement') setToken('synthetic-b')
      release(new Response(null, { status: 401 }))
      assert.equal((await pending).status, 401)
      assert.equal(getToken(), next === 'replacement' ? 'synthetic-b' : null)
      assert.deepEqual(redirects, next === 'unchanged' ? ['/ui/login'] : [])
    } finally {
      clearToken()
      globalThis.fetch = original
      Reflect.deleteProperty(globalThis, 'window')
    }
  })
}
