"""Pinned diff parser experiment. Only call on a disposable candidate checkout."""

import hashlib
from pathlib import Path

TARGET = 'mods/diff/hooks/git/parse/parse-file-diffs/parse-file-diffs.ts'
PIN = '3ba4e8f27147fb13d68f85980ddcb9250bd051ff82b92df324b54ba854566081'

# The input is an immutable JS string. Ranges are local UTF-16 offsets; no
# temporary line array or joined copy of the entire patch section escapes.
SCAN = r'''  const listed: string[] = []
  let offset = 0
  while (stdout.startsWith(':', offset)) {
    const split = stdout.indexOf('\0', offset)
    if (split < 0) return new Map()
    const end = stdout.indexOf('\0', split + 1)
    if (end < 0) return new Map()
    if (!stdout.slice(offset, split).endsWith(UNMERGED_STATUS)) {
      listed.push(stdout.slice(split + 1, end))
    }
    offset = end + 1
  }
  if (stdout[offset] === '\0') offset++
  const starts: number[] = []
  const headers: string[] = []
  while (offset < stdout.length) {
    const newline = stdout.indexOf('\n', offset)
    if (stdout.startsWith(FILE_HEADER_START, offset)) {
      const header = stdout.slice(offset, newline < 0 ? stdout.length : newline)
      if (header !== headers.at(-1)) {
        starts.push(offset)
        headers.push(header)
      }
    }
    if (newline < 0) break
    offset = newline + 1
  }

'''


def apply(repo: Path):
    path = repo / TARGET
    original = path.read_bytes()
    if hashlib.sha256(original).hexdigest() != PIN:
        raise ValueError('unreviewed parser')
    text = original.decode()
    text = text[:text.index('  const fields =')] + SCAN + text[text.index('  const isWhole ='):]
    text = text.replace('rows[start]', 'headers[nth]').replace("    patchAt !== -1 &&\n", '')
    text = text.replace(r"rows.slice(start, end).join('\n') + (isLast ? '' : '\n')", 'stdout.slice(start, end)')
    if 'rows.' in text or 'patchAt' in text:
        raise AssertionError('incomplete replacement')
    path.write_text(text)
    return {'file': TARGET, 'original': PIN, 'candidate': hashlib.sha256(text.encode()).hexdigest()}
