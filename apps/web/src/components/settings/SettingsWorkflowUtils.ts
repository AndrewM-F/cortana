import type {
  DesktopPortableSettings,
  DesktopSettings,
  DesktopSettingsUpdate,
  SourceSettings,
} from '../../types'

/** The parts of the settings a person edits; everything else is reported by the native side. */
function editableParts({
  workspaces,
  sources,
  auth_principals,
  embedding,
  query,
  memory,
  ingestion,
  runtime,
}: DesktopSettings): DesktopPortableSettings {
  return { workspaces, sources, auth_principals, embedding, query, memory, ingestion, runtime }
}

/** A save of these settings, which the desktop refuses when others were saved since. */
export const settingsUpdate = (
  settings: DesktopSettings,
  secrets: DesktopSettingsUpdate['secrets'] = []
): DesktopSettingsUpdate => ({
  ...editableParts(settings),
  revision: settings.revision,
  secrets,
})

/** Whether the desktop refused a save because the settings are no longer the ones it started from. */
export const isOutdatedSave = (message: string) => message.includes('changed outside this window')

type Keyed = { id?: string; name?: string; principal?: string }
const keyOf = (item: Keyed) => item.id ?? item.name ?? item.principal
const same = (left: unknown, right: unknown) => JSON.stringify(left) === JSON.stringify(right)

/** `next` with every field that `draft` changed since `base` put on top. */
function mergeEdits(base: unknown, draft: unknown, next: unknown): unknown {
  if (same(base, draft)) return next
  if (![base, draft, next].every((value) => value && typeof value === 'object')) return draft
  if (!Array.isArray(draft)) {
    const [from, edited, onto] = [base, draft, next] as Record<string, unknown>[]
    return Object.fromEntries(
      Object.keys({ ...onto, ...edited }).map((key) => [
        key,
        mergeEdits(from[key], edited[key], onto[key]),
      ])
    )
  }
  const [from, edited, onto] = [base, draft, next] as Keyed[][]
  // A list of plain values is one value.
  if (![...from, ...edited, ...onto].every((item) => typeof item === 'object')) return draft
  const find = (items: Keyed[], item: Keyed) =>
    items.find((candidate) => keyOf(candidate) === keyOf(item))
  return [
    // An item that is gone from `next` was removed there, unless the draft added it.
    ...edited.flatMap((item) => {
      const before = find(from, item)
      const saved = find(onto, item)
      if (!before) return [item]
      return saved ? [mergeEdits(before, item, saved)] : []
    }),
    ...onto.filter((item) => !find(from, item) && !find(edited, item)),
  ]
}

/**
 * Puts edits made while a save or a load was running on top of its result: each field that
 * differs from the settings the work started from, with sources, workspaces and principals
 * matched by name.
 */
export function keepDraftEdits(
  draft: DesktopSettings,
  startedFrom: DesktopSettings,
  next: DesktopSettings
): { settings: DesktopSettings; edited: boolean } {
  const saved = editableParts(next)
  const merged = mergeEdits(editableParts(startedFrom), editableParts(draft), saved)
  return { settings: { ...next, ...(merged as typeof saved) }, edited: !same(merged, saved) }
}

export function applyConfirmed(decision: boolean | Promise<boolean>, action: () => void): void {
  if (typeof decision === 'boolean') {
    if (decision) action()
    return
  }
  void decision.then((confirmed) => confirmed && action())
}

/** Words the readiness scan abbreviates in lower case that read as acronyms in a label. */
const READINESS_ACRONYMS = new Set(['acl', 'api'])

/**
 * Turns a readiness check id such as `api-health` into the label shown on its
 * card: sentence case with acronyms upper-cased ("API health").
 */
export function readinessCheckLabel(name: string): string {
  const words = name
    .split(/[-_\s]+/)
    .filter(Boolean)
    .map((word) => (READINESS_ACRONYMS.has(word.toLowerCase()) ? word.toUpperCase() : word))
  const label = words.join(' ')
  return label.charAt(0).toUpperCase() + label.slice(1)
}

/** Labels of the readiness checks that did not pass, in scan order. */
export function failedReadinessCheckLabels(
  checks: ReadonlyArray<{ name: string; passed: boolean }>
): string[] {
  return checks.filter((check) => !check.passed).map((check) => readinessCheckLabel(check.name))
}

/**
 * Chip state for a finished source or installer job. A cancelled job is a
 * deliberate stop, not a failure, so it reads "Cancelled" in the neutral tone.
 */
export function jobGlyphState(status: string): {
  passed: boolean
  cancelled: boolean
  pending: boolean
} {
  return {
    passed: status === 'succeeded',
    cancelled: status === 'cancelled',
    pending: status === 'running' || status === 'cancelling',
  }
}

/** The muted line under a source card's title; external commands live in the TOML file, not a path. */
export function sourceSubtitle(source: SourceSettings): string {
  if (source.kind === 'external') return 'Command managed in the TOML file'
  if (source.kind === 'filesystem' || source.kind === 'buzz') {
    return source.root || 'No folder selected'
  }
  // Repositories stay on a source whose connector was changed, where they mean nothing.
  if (source.kind.startsWith('git') && source.repositories.length)
    return source.repositories.slice(0, 2).join(', ')
  if (source.kind === 'github') {
    return source.token_path || source.token_env || 'GitHub account not connected'
  }
  if (source.kind === 'slack') {
    return source.team_names.join(', ') || source.token_path || 'Slack account not connected'
  }
  if (
    source.kind === 'google-drive' ||
    source.kind === 'gmail' ||
    source.kind === 'google-calendar'
  ) {
    return source.token_path || 'Google account not connected'
  }
  if (source.kind === 'discord') {
    return source.servers.length
      ? `${source.servers.length} server${source.servers.length === 1 ? '' : 's'} selected`
      : source.token_path || 'Discord account not connected'
  }
  if (source.kind === 'apple-notes') {
    return source.folders?.length ? source.folders.join(', ') : 'All Apple Notes folders'
  }
  return source.name || 'Not connected'
}

/** One item per comma or line, trimmed, blanks dropped. */
export function splitList(value: string, separator: string | RegExp = /[,\n]/): string[] {
  return value
    .split(separator)
    .map((item) => item.trim())
    .filter(Boolean)
}

/** One item per line, trimmed, blanks dropped; an item may hold commas. */
export const splitLines = (value: string): string[] => splitList(value, '\n')
