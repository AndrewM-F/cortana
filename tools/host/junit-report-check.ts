import { access, stat } from 'node:fs/promises'
import { Effect } from 'effect'
import { hostNative } from './operation-effect.ts'

const nonEmptyFileEffect = (path: string) =>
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

export function missingReportsEffect(
  paths: readonly string[],
  isNonEmptyFile?: (path: string) => boolean
) {
  return Effect.gen(function* () {
    const missing: string[] = []
    for (const path of paths) {
      const present = isNonEmptyFile
        ? yield* Effect.sync(() => isNonEmptyFile(path))
        : yield* nonEmptyFileEffect(path)
      if (!present) missing.push(path)
    }
    return missing
  })
}

export function reportsPresentEffect(
  lane: string,
  paths: readonly string[],
  isNonEmptyFile?: (path: string) => boolean,
  log: (message: string) => void = console.error
) {
  return Effect.gen(function* () {
    const missing = yield* missingReportsEffect(paths, isNonEmptyFile)
    for (const path of missing)
      yield* Effect.sync(() => log(`${lane}: no JUnit report at ${path}; the lane has failed`))
    return missing.length === 0
  })
}
