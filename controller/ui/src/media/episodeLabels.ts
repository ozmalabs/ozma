interface EpisodeRow {
  media_type: string
  title: string
  release_year?: number | null
  provider_item_id: string
  provider_ids?: Record<string, string> | null
  metadata?: Record<string, unknown>
  media_identity?: { work_id: string; edition_id: string } | null
}

interface EpisodeLabel {
  series?: string
  season?: number
  episode?: number
  option?: number
}

function coordinate(value: unknown): number | undefined {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0 ? value : undefined
}

function seriesName(row: EpisodeRow): string | undefined {
  const facts = row.metadata
  if (!facts || typeof facts.SeriesName !== 'string') return
  const name = facts.SeriesName.trim().normalize('NFC').replace(/ +/g, ' ')
  // Only the public name is displayable. Reject path-like and identifier-shaped
  // values, including provider IDs accidentally copied into the name field.
  if (!name || /[\\/\p{Cc}\p{Bidi_Control}]|^[a-z][\w+.-]*:\S|%2f|%5c/iu.test(name.normalize('NFKC'))) return
  if (/\b[a-f\d-]{24,}\b/i.test(name) || !/[^\p{Cf}\s]/u.test(name)) return
  const ids = [row.provider_item_id, facts.Id, facts.SeriesId, facts.SeasonId, facts.ParentId,
    row.media_identity?.work_id, row.media_identity?.edition_id, ...Object.values(row.provider_ids ?? {})]
  if (ids.some(id => typeof id === 'string' && (name === id || (id.length >= 6 && name.includes(id))))) return
  return name
}

// Work and series identity cannot be inferred from a shared title or coordinate.
// Number only visually colliding options, in loaded result order across pages.
export function episodeLabels(rows: readonly EpisodeRow[]): string[] {
  const groups = new Map<string, EpisodeLabel>()
  const labels = rows.map(row => {
    if (row.media_type !== 'episode') return
    const label: EpisodeLabel = {
      series: seriesName(row),
      season: coordinate(row.metadata?.ParentIndexNumber),
      episode: coordinate(row.metadata?.IndexNumber),
    }
    const key = JSON.stringify([row.title.normalize('NFC').trim().replace(/\s+/g, ' '), row.release_year,
      label.series, label.season, label.episode])
    const previous = groups.get(key)
    if (previous) {
      previous.option ??= 1
      label.option = previous.option + 1
    }
    groups.set(key, label)
    return label
  })
  return labels.map(label => {
    if (!label) return ''
    const { series, season, episode, option } = label
    return [series, season !== undefined && `Season ${season}`,
      episode !== undefined && `Episode ${episode}`, option && `Option ${option}`]
      .filter(Boolean).join(' · ')
  })
}
