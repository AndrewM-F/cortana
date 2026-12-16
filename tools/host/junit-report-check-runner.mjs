import { Cause, Effect, Exit, Option, Result } from 'effect'
import { existsSync, statSync } from 'node:fs'
import { missingReportsEffect, reportsPresentEffect } from './junit-report-check.mjs'

/** @template T @param {Effect.Effect<T, import('./operation-effect.mjs').HostOperationFailure>} effect @returns {T} */
function runSync(effect) {
  const result = Effect.runSyncExit(effect)
  if (Exit.isSuccess(result)) return result.value
  const failure = Cause.findErrorOption(result.cause)
  if (Option.isSome(failure)) throw failure.value.original
  const defect = Cause.findDefect(result.cause)
  if (Result.isSuccess(defect)) throw defect.success
  throw new Error('JUnit report check interrupted')
}

/** @param {string} path */
const nonEmptyFile = (path) => existsSync(path) && statSync(path).size > 0

/** @param {readonly string[]} paths @param {(path: string) => boolean} [isNonEmptyFile] */
export function missingReports(paths, isNonEmptyFile) {
  return runSync(missingReportsEffect(paths, isNonEmptyFile ?? nonEmptyFile))
}

/**
 * @param {string} lane
 * @param {readonly string[]} paths
 * @param {(path: string) => boolean} [isNonEmptyFile]
 * @param {(message: string) => void} [log]
 */
export function reportsPresent(lane, paths, isNonEmptyFile, log = console.error) {
  return runSync(reportsPresentEffect(lane, paths, isNonEmptyFile ?? nonEmptyFile, log))
}
