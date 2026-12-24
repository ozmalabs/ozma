export interface HlsFailureShape {
  fatal?: boolean
  details?: unknown
  response?: { code?: unknown } | null
}

const TERMINAL_HTTP_STATUSES = new Set([401, 403, 404])
const TERMINAL_PROCESSING_DETAILS = new Set([
  'manifestParsingError',
  'levelParsingError',
  'fragParsingError',
  'bufferAddCodecError',
  'bufferIncompatibleCodecsError',
  'keyLoadError',
])

/**
 * Classify fatal, denied and terminal HLS processing errors.  Recoverable
 * transient errors return null so hls.js can retry them.
 */
export function hlsFailureMessage(data: HlsFailureShape): string | null {
  const status = data.response?.code
  if (typeof status === 'number' && TERMINAL_HTTP_STATUSES.has(status)) {
    return `HLS playback stopped: media request returned HTTP ${status}.`
  }
  if (data.fatal === true) {
    const details = typeof data.details === 'string' && data.details
      ? data.details
      : 'processing failed'
    return `HLS playback stopped: ${details}`
  }
  if (typeof data.details === 'string' && TERMINAL_PROCESSING_DETAILS.has(data.details)) {
    return `HLS playback stopped: ${data.details}`
  }
  return null
}
