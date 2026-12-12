import { existsSync, statSync } from 'node:fs'
import { Effect } from 'effect'

/** @param {string} path */
const nonEmptyFile = (path) => existsSync(path) && statSync(path).size > 0

/**
 * @param {readonly string[]} paths
 * @param {(path: string) => boolean} [isNonEmptyFile]
 */
export function missingReportsEffect(paths, isNonEmptyFile = nonEmptyFile) {
  return Effect.gen(function* () {
    /** @type {string[]} */
    const missing = []
    for (const path of paths) {
      if (!(yield* Effect.sync(() => isNonEmptyFile(path)))) missing.push(path)
    }
    return missing
  })
}

/**
 * @param {string} lane
 * @param {readonly string[]} paths
 * @param {(path: string) => boolean} [isNonEmptyFile]
 * @param {(message: string) => void} [log]
 */
export function reportsPresentEffect(
  lane,
  paths,
  isNonEmptyFile = nonEmptyFile,
  log = console.error
) {
  return Effect.gen(function* () {
    const missing = yield* missingReportsEffect(paths, isNonEmptyFile)
    for (const path of missing)
      yield* Effect.sync(() => log(`${lane}: no JUnit report at ${path}; the lane has failed`))
    return missing.length === 0
  })
}
