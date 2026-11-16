// A fleet qualification run reads each suite's JUnit report, so a suite that passed without
// leaving one has not shown anything. Bun and pytest both exit 0 when the report cannot be
// written; the lanes call this after they run.
import { existsSync, statSync } from 'node:fs'

const nonEmptyFile = (path) => existsSync(path) && statSync(path).size > 0

/** The reports among `paths` that are missing or empty. */
export function missingReports(paths, isNonEmptyFile = nonEmptyFile) {
  return paths.filter((path) => !isNonEmptyFile(path))
}

/** Print each missing report and say whether every one is there. */
export function reportsPresent(lane, paths, isNonEmptyFile = nonEmptyFile, log = console.error) {
  const missing = missingReports(paths, isNonEmptyFile)
  for (const path of missing) log(`${lane}: no JUnit report at ${path}; the lane has failed`)
  return missing.length === 0
}
