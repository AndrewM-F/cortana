// How the M7 visual audit splits across CI shards.
//
// Shard 1 audits the primary theme (themes[0]) and runs the theme-independent
// checks; the other themes are dealt out so each shard carries about the same
// load. The theme-independent checks cost about as much as
// LEAD_SHARD_EXTRA_THEME_COST themes (measured on CI), so shard 1 takes that
// many fewer of the other themes. Every theme lands in exactly one shard.
export const LEAD_SHARD_EXTRA_THEME_COST = 5

export function parseShard(value) {
  const [index, count] = (value ?? '1/1').split('/').map(Number)
  if (
    !(
      Number.isInteger(count) &&
      Number.isInteger(index) &&
      count >= 1 &&
      index >= 1 &&
      index <= count
    )
  ) {
    throw new Error(`Invalid --shard ${value}`)
  }
  return { index, count }
}

export function themesForShard(themes, index, count) {
  if (count === 1) return themes
  const [primaryTheme, ...otherThemes] = themes
  const perShard = (themes.length + LEAD_SHARD_EXTRA_THEME_COST) / count
  const leadOtherCount = Math.max(
    0,
    Math.min(otherThemes.length, Math.round(perShard - 1 - LEAD_SHARD_EXTRA_THEME_COST))
  )
  if (index === 1) return [primaryTheme, ...otherThemes.slice(0, leadOtherCount)]
  return otherThemes
    .slice(leadOtherCount)
    .filter((_, position) => position % (count - 1) === index - 2)
}
