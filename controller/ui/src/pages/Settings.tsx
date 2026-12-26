import { useState, useEffect, FormEvent } from 'react'
import { apiFetch } from '../api/client'

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

interface ConnectStatus {
  authenticated: boolean
  tier: string
  email?: string
  account_email?: string
  subdomain?: string
  usage?: { nodes: number; controllers: number }
  limits?: { controllers: number; nodes: number }
}

interface CurrentUser {
  id: string
  username: string
  display_name?: string
  role: string
  auth_enabled: boolean
}

interface BillingStatus {
  enabled?: boolean
  mode?: string
  plan?: string
  subscription_status?: string
  message?: string
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

function Section({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section className="bg-white rounded-xl shadow-sm border border-gray-200 p-6 space-y-4">
      <h2 className="text-base font-semibold text-gray-500 uppercase tracking-wide">{title}</h2>
      {children}
    </section>
  )
}

function Field({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <label className="flex flex-col gap-1 text-sm text-gray-700">
      <span className="font-medium">{label}</span>
      {children}
    </label>
  )
}

const inputCls =
  'border border-gray-300 rounded-lg px-3 py-2 text-sm focus:outline-none focus:ring-2 focus:ring-indigo-500 bg-white'

const btnPrimary =
  'bg-indigo-600 text-white text-sm font-medium px-4 py-2 rounded-lg hover:bg-indigo-700 disabled:opacity-50 disabled:cursor-not-allowed'

const btnDanger =
  'border border-red-300 text-red-600 text-sm font-medium px-4 py-2 rounded-lg hover:bg-red-50 disabled:opacity-50'

// ---------------------------------------------------------------------------
// Connect section
// ---------------------------------------------------------------------------

function ConnectSection() {
  const [status, setStatus] = useState<ConnectStatus | null>(null)
  const [loading, setLoading] = useState(true)
  const [email, setEmail] = useState('')
  const [password, setPassword] = useState('')
  const [invitationCode, setInvitationCode] = useState('')
  const [activationEmail, setActivationEmail] = useState('')
  const [activationPassword, setActivationPassword] = useState('')
  const [activationWorking, setActivationWorking] = useState(false)
  const [activationError, setActivationError] = useState<string | null>(null)
  const [activationSuccess, setActivationSuccess] = useState<string | null>(null)
  const [working, setWorking] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [success, setSuccess] = useState<string | null>(null)
  const [subdomainInput, setSubdomainInput] = useState('')
  const [subdomainWorking, setSubdomainWorking] = useState(false)
  const [subdomainError, setSubdomainError] = useState<string | null>(null)
  const [billing, setBilling] = useState<BillingStatus | null>(null)
  const [billingLoading, setBillingLoading] = useState(false)
  const [billingWorking, setBillingWorking] = useState<'checkout' | 'portal' | null>(null)
  const [billingMessage, setBillingMessage] = useState<string | null>(null)
  const [billingError, setBillingError] = useState<string | null>(null)

  useEffect(() => { fetchStatus() }, [])
  useEffect(() => {
    if (status?.authenticated) void fetchBillingStatus()
    else {
      setBilling(null)
      setBillingMessage(null)
      setBillingError(null)
    }
  }, [status?.authenticated])

  async function fetchStatus() {
    setLoading(true)
    try {
      const r = await apiFetch('/api/v1/connect/status')
      if (r.ok) setStatus(await r.json())
    } catch { /* ignore */ } finally { setLoading(false) }
  }

  async function handleLogin(e: FormEvent) {
    e.preventDefault()
    setError(null); setSuccess(null); setWorking(true)
    try {
      const r = await apiFetch('/api/v1/connect/login', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ email, password }),
      })
      const data = await r.json()
      if (!r.ok || data.ok === false) throw new Error(data.detail ?? data.error ?? 'Login failed')
      setSuccess(`Connected! Tier: ${data.tier}`)
      setPassword('')
      await fetchStatus()
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Login failed')
    } finally { setWorking(false) }
  }

  async function handleActivate(e: FormEvent) {
    e.preventDefault()
    setActivationError(null); setActivationSuccess(null); setActivationWorking(true)
    try {
      const r = await apiFetch('/api/v1/connect/activate', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          invitation_code: invitationCode.trim(),
          email: activationEmail.trim(),
          password: activationPassword,
        }),
      })
      const data = await r.json().catch(() => ({}))
      if (!r.ok || data.ok === false) throw new Error(data.detail ?? data.error ?? 'Could not activate this invitation')
      setActivationSuccess('Alpha account activated. You can now link this controller with your email and password.')
      setInvitationCode(''); setActivationPassword('')
      setEmail(activationEmail.trim())
      setActivationEmail('')
      await fetchStatus()
    } catch (err) {
      setActivationError(err instanceof Error ? err.message : 'Could not activate this invitation')
    } finally { setActivationWorking(false) }
  }

  async function fetchBillingStatus() {
    setBillingLoading(true); setBillingError(null)
    try {
      const r = await apiFetch('/api/v1/connect/billing/status')
      const data = await r.json().catch(() => ({}))
      if (!r.ok) throw new Error(data.detail ?? data.error ?? `Could not load billing status (${r.status})`)
      setBilling(data)
    } catch (err) {
      setBillingError(err instanceof Error ? err.message : 'Could not load billing status')
    } finally { setBillingLoading(false) }
  }

  async function handleBillingAction(action: 'checkout' | 'portal') {
    setBillingWorking(action); setBillingError(null); setBillingMessage(null)
    try {
      const r = await apiFetch(`/api/v1/connect/billing/${action}`, {
        method: 'POST',
      })
      const data = await r.json().catch(() => ({}))
      if (!r.ok) throw new Error(data.detail ?? data.error ?? `Could not request ${action}`)
      setBillingMessage(data.message ?? (action === 'checkout'
        ? 'Checkout is a stub for the selected-user alpha. No payment was started or collected.'
        : 'The billing portal is a stub for the selected-user alpha. No payment was started or collected.'))
      await fetchBillingStatus()
    } catch (err) {
      setBillingError(err instanceof Error ? err.message : `Could not request ${action}`)
    } finally { setBillingWorking(null) }
  }

  async function handleLogout() {
    setError(null); setSuccess(null)
    try {
      await apiFetch('/api/v1/connect/logout', { method: 'POST' })
      setSuccess('Disconnected from Ozma Connect.')
      await fetchStatus()
    } catch { setError('Logout failed') }
  }

  async function handleClaimSubdomain(e: FormEvent) {
    e.preventDefault()
    setSubdomainError(null)
    if (!subdomainInput.trim()) { setSubdomainError('Subdomain cannot be empty'); return }
    if (!/^[a-z0-9-]+$/.test(subdomainInput)) {
      setSubdomainError('Only lowercase letters, numbers, and hyphens allowed')
      return
    }
    setSubdomainWorking(true)
    try {
      const r = await apiFetch('/api/v1/subdomain/claim', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ username: subdomainInput }),
      })
      const data = await r.json()
      if (!r.ok) throw new Error(data.detail ?? 'Claim failed')
      setSuccess(`Subdomain claimed: ${data.domain}`)
      await fetchStatus()
    } catch (err) {
      setSubdomainError(err instanceof Error ? err.message : 'Claim failed')
    } finally { setSubdomainWorking(false) }
  }

  if (loading) return <p className="text-sm text-gray-400">Loading Connect status…</p>

  const accountEmail = status?.account_email ?? status?.email

  return (
    <Section title="Ozma Connect">
      {error && <p className="text-sm text-red-600">{error}</p>}
      {success && <p className="text-sm text-green-600">{success}</p>}

      {status?.authenticated ? (
        <div className="space-y-3">
          <div className="flex items-center gap-2">
            <span className="w-2 h-2 rounded-full bg-green-500 flex-shrink-0" />
            <span className="text-sm font-medium text-gray-800">
              {accountEmail ?? 'Connected'}
            </span>
            <span className={`text-xs px-2 py-0.5 rounded-full font-medium ${
              status.tier === 'pro' ? 'bg-purple-100 text-purple-700'
              : status.tier === 'team' ? 'bg-blue-100 text-blue-700'
              : 'bg-gray-100 text-gray-600'
            }`}>
              {status.tier}
            </span>
          </div>

          {status.subdomain ? (
            <p className="text-sm text-gray-600">
              Subdomain:{' '}
              <a
                href={`https://${status.subdomain}`}
                target="_blank"
                rel="noopener noreferrer"
                className="text-indigo-600 hover:underline font-medium"
              >
                {status.subdomain}
              </a>
            </p>
          ) : (
            <form onSubmit={handleClaimSubdomain} className="space-y-2">
              <p className="text-sm text-gray-500">Claim a public subdomain for remote access:</p>
              <div className="flex gap-2 items-center">
                <input
                  type="text"
                  placeholder="your-name"
                  value={subdomainInput}
                  onChange={e => setSubdomainInput(e.target.value.toLowerCase())}
                  className={`${inputCls} flex-1`}
                />
                <span className="text-sm text-gray-400 whitespace-nowrap">.c.ozma.dev</span>
                <button type="submit" disabled={subdomainWorking} className={btnPrimary}>
                  {subdomainWorking ? 'Claiming…' : 'Claim'}
                </button>
              </div>
              {subdomainError && <p className="text-sm text-red-600">{subdomainError}</p>}
            </form>
          )}

          {status.usage && (
            <p className="text-xs text-gray-400">
              Nodes: {status.usage.nodes}
              {status.limits && status.limits.nodes > 0 ? ` / ${status.limits.nodes}` : ''}
            </p>
          )}

          <div className="space-y-3 border-t border-gray-100 pt-4">
            <h3 className="text-sm font-semibold text-gray-700">Alpha billing</h3>
            <p className="text-sm text-gray-600">
              Billing controls are placeholders. No payments are active or collected during this alpha.
            </p>
            {billingLoading ? (
              <p className="text-xs text-gray-500">Loading billing status…</p>
            ) : billing ? (
              <p className="text-sm text-gray-600">
                Status: <span className="font-medium">
                  {[billing.mode, billing.plan, billing.subscription_status].filter(Boolean).join(' · ') || (billing.enabled ? 'enabled' : 'disabled')}
                </span>
                {billing.message ? ` — ${billing.message}` : ''}
              </p>
            ) : null}
            {billingError && <p className="text-sm text-red-600">{billingError}</p>}
            {billingMessage && <p className="text-sm text-green-700">{billingMessage}</p>}
            <div className="flex flex-wrap gap-2">
              <button onClick={() => handleBillingAction('checkout')} disabled={billingWorking !== null} className={btnPrimary}>
                {billingWorking === 'checkout' ? 'Opening…' : 'Checkout (stub)'}
              </button>
              <button onClick={() => handleBillingAction('portal')} disabled={billingWorking !== null} className={inputCls}>
                {billingWorking === 'portal' ? 'Opening…' : 'Billing portal (stub)'}
              </button>
            </div>
          </div>

          <button onClick={handleLogout} className={btnDanger}>
            Disconnect account
          </button>
        </div>
      ) : (
        <div className="space-y-5">
          {activationError && <p className="text-sm text-red-600">{activationError}</p>}
          {activationSuccess && <p className="text-sm text-green-700">{activationSuccess}</p>}
          <form onSubmit={handleActivate} className="space-y-3">
            <h3 className="text-sm font-semibold text-gray-700">Activate an invitation</h3>
            <p className="text-sm text-gray-600">
              Ozma Connect alpha accounts are invite-only. Enter the invitation code and the email and password bound to your invitation.
            </p>
            <Field label="Invitation code">
              <input type="text" required autoComplete="one-time-code" value={invitationCode}
                onChange={e => setInvitationCode(e.target.value)} className={inputCls} />
            </Field>
            <Field label="Email">
              <input type="email" required autoComplete="email" value={activationEmail}
                onChange={e => setActivationEmail(e.target.value)} className={inputCls} placeholder="you@example.com" />
            </Field>
            <Field label="Password">
              <input type="password" required minLength={12} maxLength={1024} autoComplete="new-password"
                value={activationPassword} onChange={e => setActivationPassword(e.target.value)} className={inputCls} />
            </Field>
            <button type="submit" disabled={activationWorking} className={`${btnPrimary} w-full`}>
              {activationWorking ? 'Activating…' : 'Activate invitation'}
            </button>
          </form>

          <form onSubmit={handleLogin} className="space-y-3 border-t border-gray-100 pt-4">
            <h3 className="text-sm font-semibold text-gray-700">Link an existing alpha account</h3>
            <p className="text-sm text-gray-600">
              Link this controller to Ozma Connect for remote access and cloud features.
            </p>
            <Field label="Email">
              <input type="email" required value={email} onChange={e => setEmail(e.target.value)}
                className={inputCls} placeholder="you@example.com" autoComplete="email" />
            </Field>
            <Field label="Password">
              <input type="password" required value={password} onChange={e => setPassword(e.target.value)}
                className={inputCls} placeholder="••••••••" autoComplete="current-password" />
            </Field>
            <button type="submit" disabled={working} className={`${btnPrimary} w-full`}>
              {working ? 'Linking…' : 'Link to Ozma Connect'}
            </button>
          </form>
        </div>
      )}
    </Section>
  )
}

// ---------------------------------------------------------------------------
// Change-password section
// ---------------------------------------------------------------------------

function ChangePasswordSection({ user }: { user: CurrentUser }) {
  const [newPass, setNewPass] = useState('')
  const [confirm, setConfirm] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [success, setSuccess] = useState<string | null>(null)
  const [loading, setLoading] = useState(false)

  async function handleSubmit(e: FormEvent) {
    e.preventDefault()
    setError(null); setSuccess(null)
    if (!newPass) { setError('Password cannot be empty'); return }
    if (newPass.length < 8) { setError('Password must be at least 8 characters'); return }
    if (newPass !== confirm) { setError('Passwords do not match'); return }
    setLoading(true)
    try {
      const r = await fetch('/api/v1/users/me', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ password: newPass }),
      })
      if (!r.ok) {
        const data = await r.json().catch(() => ({}))
        throw new Error(data.detail ?? data.error ?? `HTTP ${r.status}`)
      }
      setSuccess('Password updated.')
      setNewPass(''); setConfirm('')
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to update password')
    } finally { setLoading(false) }
  }

  return (
    <Section title="Account">
      <div className="text-sm text-gray-600 space-y-1">
        <p>Username: <span className="font-medium">{user.username}</span></p>
        <p>Role: <span className="font-medium capitalize">{user.role}</span></p>
      </div>

      <form onSubmit={handleSubmit} className="space-y-3 pt-3 border-t border-gray-100">
        <h3 className="text-sm font-semibold text-gray-700">Change Password</h3>
        <Field label="New password">
          <input
            type="password"
            value={newPass}
            onChange={e => setNewPass(e.target.value)}
            className={inputCls}
            placeholder="Min. 8 characters"
            autoComplete="new-password"
          />
        </Field>
        <Field label="Confirm new password">
          <input
            type="password"
            value={confirm}
            onChange={e => setConfirm(e.target.value)}
            className={inputCls}
            placeholder="Repeat new password"
            autoComplete="new-password"
          />
        </Field>
        {error && <p className="text-sm text-red-600">{error}</p>}
        {success && <p className="text-sm text-green-600">{success}</p>}
        <button type="submit" disabled={loading} className={btnPrimary}>
          {loading ? 'Saving…' : 'Update password'}
        </button>
      </form>
    </Section>
  )
}

// ---------------------------------------------------------------------------
// Main page
// ---------------------------------------------------------------------------

export default function Settings() {
  const [currentUser, setCurrentUser] = useState<CurrentUser | null>(null)

  useEffect(() => {
    fetch('/api/v1/users/me')
      .then(r => r.ok ? r.json() : null)
      .then(data => { if (data) setCurrentUser(data) })
      .catch(() => {})
  }, [])

  return (
    <div className="max-w-2xl mx-auto py-8 px-4 space-y-6">
      <h1 className="text-2xl font-bold text-gray-900">Settings</h1>

      {/* ── Ozma Connect ──────────────────────────────────────────── */}
      <ConnectSection />

      {/* ── Account / password (only when auth is enabled) ────────── */}
      {currentUser?.auth_enabled && (
        <ChangePasswordSection user={currentUser} />
      )}

      {/* ── Controller info ───────────────────────────────────────── */}
      <Section title="Controller">
        <div className="text-sm text-gray-600 space-y-2">
          <p>
            API docs:{' '}
            <a href="/docs" target="_blank" rel="noopener noreferrer" className="text-indigo-600 hover:underline">
              /docs
            </a>
          </p>
          <p>
            Prometheus metrics: {currentUser?.auth_enabled === false
              ? <a href="/metrics" target="_blank" rel="noopener noreferrer" className="text-indigo-600 hover:underline">/metrics</a>
              : <span>Use an authorized monitoring client to read <code>/metrics</code>.</span>}
          </p>
          <p>
            GraphQL: If enabled, send queries to <code>/graphql</code> with a GraphQL client.
          </p>
        </div>
      </Section>
    </div>
  )
}
