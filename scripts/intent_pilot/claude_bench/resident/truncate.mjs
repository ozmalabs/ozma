// Owned compatible implementation of the published diff layout helper
// truncateStart (Claude Code revision c0b4966359f4063b7c3fbf190e8fa3aa31c10c60).
// It keeps the upstream number/String semantics, including lone surrogates
// and non-integer budgets, without importing the upstream module at runtime.

const FIRST_WIDE_POINT = 0x0300
const WIDE_RANGES = [
  [0x1100, 0x115f],
  [0x2e80, 0x303e],
  [0x3041, 0x33ff],
  [0x3400, 0x4dbf],
  [0x4e00, 0x9fff],
  [0xa000, 0xa4cf],
  [0xac00, 0xd7a3],
  [0xf900, 0xfaff],
  [0xfe30, 0xfe4f],
  [0xff00, 0xff60],
  [0xffe0, 0xffe6],
  [0x1f300, 0x1f64f],
  [0x1f900, 0x1f9ff],
  [0x20000, 0x3fffd],
]
const ZERO_WIDTH_RANGES = [
  [0x0300, 0x036f],
  [0x200b, 0x200f],
  [0xfe00, 0xfe0f],
  [0x20d0, 0x20ff],
]

function inRanges(point, ranges) {
  for (let index = 0; index < ranges.length; index++) {
    const low = ranges[index][0]
    const high = ranges[index][1]
    if (point >= low && point <= high) return true
  }
  return false
}

function cellWidthPoint(point) {
  if (point < FIRST_WIDE_POINT) return 1
  if (inRanges(point, ZERO_WIDTH_RANGES)) return 0
  if (inRanges(point, WIDE_RANGES)) return 2
  return 1
}

function chargedWidthPoint(point) {
  const width = cellWidthPoint(point)
  return width < 1 ? 1 : width
}

export function cellWidth(text) {
  let width = 0
  for (const character of text) {
    width += cellWidthPoint(character.codePointAt(0) ?? 0)
  }
  return width
}

export function chargedWidth(text) {
  let width = 0
  for (const character of text) {
    width += chargedWidthPoint(character.codePointAt(0) ?? 0)
  }
  return width
}

export function truncateStart(text, cells) {
  if (chargedWidth(text) <= cells) return text
  const characters = Array.from(text)
  let start = characters.length
  let keptWidth = 0
  for (let at = characters.length - 1; at >= 0; at--) {
    const width = chargedWidthPoint(characters[at].codePointAt(0) ?? 0)
    if (keptWidth + width + 1 > cells) break
    keptWidth += width
    start = at
  }
  return '…' + characters.slice(start).join('')
}
