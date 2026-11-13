import { readFileSync } from 'node:fs'
import { join } from 'node:path'

/** Release sections the packaged changelog keeps; older notes stay in the repository. */
const CHANGELOG_RELEASES = 20

/**
 * The heading and the newest `releases` `## ` sections of a release-please
 * changelog. The updater sends the changelog with every status reply, so the
 * packaged copy carries recent releases only.
 */
export function recentChangelog(changelog: string, releases = CHANGELOG_RELEASES): string {
  const sections = changelog.split(/^(?=## )/m)
  return `${sections
    .slice(0, releases + 1)
    .join('')
    .trimEnd()}\n`
}

/**
 * The changelog scripts/stage.ts writes to `Resources/app/CHANGELOG.md`, read
 * when the updater starts rather than bundled into the host; pass the host
 * entry's `import.meta.dir`. Empty when it is missing.
 */
export function packagedChangelog(entryDirectory: string): string {
  try {
    return readFileSync(join(entryDirectory, '..', 'CHANGELOG.md'), 'utf8')
  } catch {
    return ''
  }
}
