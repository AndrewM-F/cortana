import { access, stat } from 'node:fs/promises'
import { Effect } from 'effect'
import { hostNative } from './operation-effect.mjs'

/** @param {string} path */
const nonEmptyFileEffect = (path) =>
  Effect.gen(function* () {
    const exists = yield* hostNative(async () => {
      try {
        await access(path)
        return true
      } catch {
        return false
      }
    })
    return exists && (yield* hostNative(() => stat(path))).size > 0
  })

/**
 * @param {readonly string[]} paths
 * @param {(path: string) => boolean} [isNonEmptyFile]
 */
export function missingReportsEffect(paths, isNonEmptyFile) {
  return Effect.gen(function* () {
    /** @type {string[]} */
    const missing = []
    for (const path of paths) {
      const present = isNonEmptyFile
        ? yield* Effect.sync(() => isNonEmptyFile(path))
        : yield* nonEmptyFileEffect(path)
      if (!present) missing.push(path)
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
export function reportsPresentEffect(lane, paths, isNonEmptyFile, log = console.error) {
  return Effect.gen(function* () {
    const missing = yield* missingReportsEffect(paths, isNonEmptyFile)
    for (const path of missing)
      yield* Effect.sync(() => log(`${lane}: no JUnit report at ${path}; the lane has failed`))
    return missing.length === 0
  })
}
