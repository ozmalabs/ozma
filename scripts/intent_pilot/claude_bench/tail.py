"""Apply the native kernel's suffix algorithm within the supported TS host."""

from hashlib import sha256
from pathlib import Path

TARGET = 'mods/diff/hooks/views/layout/truncate-start/truncate-start.ts'
PIN = '2911afe93f402968503a12f4316323d8b21a64547ae832953b94257fff067bdb'
BODY = '''  let start = text.length
  let used = 1
  while (start > 0) {
    let at = start - 1
    const low = text.charCodeAt(at)
    if (low >= 0xdc00 && low <= 0xdfff && at > 0) {
      const high = text.charCodeAt(at - 1)
      if (high >= 0xd800 && high <= 0xdbff) at--
    }
    used += chargedWidth(text.slice(at, start))
    if (used > cells) break
    start = at
  }
  return `…${text.slice(start)}`
}
'''


def apply(repo: Path):
    path = repo / TARGET
    raw = path.read_bytes()
    if sha256(raw).hexdigest() != PIN:
        raise ValueError('unreviewed truncateStart')
    text = raw.decode()
    path.write_text(text[:text.index('  const characters =')] + BODY)
    return {'file': TARGET, 'original': PIN, 'candidate': sha256(path.read_bytes()).hexdigest()}
