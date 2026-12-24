// Same-origin media URL checks for direct content tickets and HLS requests.
// These run before the browser attaches a bearer token or starts playback.

/** Match urllib.parse.quote(value, safe="") used by the controller. */
export function encodePathSegment(value: string): string {
  return encodeURIComponent(value).replace(
    /[!'()*]/g,
    char => `%${char.charCodeAt(0).toString(16).toUpperCase()}`,
  )
}

function defaultBaseUrl(): string {
  const locationHref = (globalThis as { location?: { href?: string } }).location?.href
  return locationHref ?? 'http://localhost/'
}

function resolveSameOriginUrl(rawUrl: string, baseUrl: string): URL {
  if (typeof rawUrl !== 'string' || rawUrl.length === 0) {
    throw new Error('Media URL is missing.')
  }
  if (rawUrl !== rawUrl.trim() || /[\u0000-\u001f\u007f\\\s]/.test(rawUrl)) {
    throw new Error('Media URL contains unsafe characters.')
  }
  // Reject dot-segment traversal before the URL parser normalizes it away.
  if (/(?:^|\/)(?:\.|\.\.)(?=\/|\?|#|$)/.test(rawUrl)) {
    throw new Error('Media URL contains an unsafe path reference.')
  }
  let base: URL
  try {
    base = new URL(baseUrl)
  } catch {
    throw new Error('Media URL base is invalid.')
  }
  if (base.protocol !== 'http:' && base.protocol !== 'https:') {
    throw new Error('Media URL base must use HTTP(S).')
  }
  let parsed: URL
  try {
    parsed = new URL(rawUrl, base)
  } catch {
    throw new Error('Media URL is invalid.')
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    throw new Error('Media URL must use HTTP(S).')
  }
  if (parsed.origin !== base.origin) {
    throw new Error('Media URL must be same-origin.')
  }
  if (parsed.username || parsed.password) {
    throw new Error('Media URL must not contain credentials.')
  }
  return parsed
}

/** Validate the HLS master URL and every hls.js network request URL. */
export function validateHlsSessionUrl(
  rawUrl: string,
  sessionId: string,
  baseUrl: string = defaultBaseUrl(),
): URL {
  if (typeof sessionId !== 'string' || sessionId.length === 0) {
    throw new Error('HLS session identity is missing.')
  }
  let encodedSession: string
  try {
    encodedSession = encodePathSegment(sessionId)
  } catch {
    throw new Error('HLS session identity is invalid.')
  }
  const parsed = resolveSameOriginUrl(rawUrl, baseUrl)
  const prefix = `/api/v1/media/hls/${encodedSession}/`
  if (!parsed.pathname.startsWith(prefix)) {
    throw new Error('HLS media URL is outside the selected session prefix.')
  }
  if (parsed.search || parsed.hash) {
    throw new Error('HLS media URL must not contain a query or fragment.')
  }
  const relative = parsed.pathname.slice(prefix.length)
  if (!relative) {
    throw new Error('HLS media URL is missing its asset path.')
  }
  for (const segment of relative.split('/')) {
    if (
      !segment || segment === '.' || segment === '..'
      || !/^[A-Za-z0-9._-]+$/.test(segment)
    ) {
      throw new Error('HLS media URL contains an unsafe path reference.')
    }
  }
  return parsed
}

/** Validate that the direct media URL is exactly the selected offer content endpoint. */
export function validateDirectContentUrl(
  rawUrl: string,
  offerId: string,
  baseUrl: string = defaultBaseUrl(),
): URL {
  if (typeof offerId !== 'string' || offerId.length === 0) {
    throw new Error('Direct media offer identity is missing.')
  }
  let encodedOffer: string
  try {
    encodedOffer = encodePathSegment(offerId)
  } catch {
    throw new Error('Direct media offer identity is invalid.')
  }
  const parsed = resolveSameOriginUrl(rawUrl, baseUrl)
  const expectedPath = `/api/v1/media/offers/${encodedOffer}/content`
  if (parsed.pathname !== expectedPath) {
    throw new Error('Direct media URL is not the selected offer content endpoint.')
  }
  if (parsed.search || parsed.hash) {
    throw new Error('Direct media URL must not contain a query or fragment.')
  }
  return parsed
}
