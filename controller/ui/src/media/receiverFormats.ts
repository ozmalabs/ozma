// The tracks endpoint doesn't provide AVC parameter sets. Probe representative
// Baseline/Main/High profiles to rule out receivers without AVC support. Only
// actual playback can qualify the specific stream and level.
const avcProfiles = ['avc1.42E01E', 'avc1.4D401E', 'avc1.64001E']

type Supports = (mime: string) => boolean

export function supportsAvcFile(supports: Supports, audioCodec: string | null): boolean {
  const audio = audioCodec ? `,${audioCodec}` : ''
  return supports('video/mp4') && avcProfiles.some(codec => supports(`video/mp4; codecs="${codec}${audio}"`))
}

export function supportsHlsOutput(supports: Supports, hasAudio: boolean): boolean {
  // hls.js can also report general support based on VP9 or audio alone. The
  // local packager produces AVC and, for sources with audio, AAC-LC.
  return avcProfiles.some(codec => supports(`video/mp4; codecs="${codec}"`))
    && (!hasAudio || supports('audio/mp4; codecs="mp4a.40.2"'))
}
