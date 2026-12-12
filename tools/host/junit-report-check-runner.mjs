import { Cause, Effect, Exit, Result } from 'effect'
import { missingReportsEffect, reportsPresentEffect } from './junit-report-check.mjs'

/** @template T @param {Effect.Effect<T>} effect @returns {T} */
function runSync(effect) {
  const result = Effect.runSyncExit(effect)
  if (Exit.isSuccess(result)) return result.value
  const defect = Cause.findDefect(result.cause)
  if (Result.isSuccess(defect)) throw defect.success
  throw new Error('JUnit report check interrupted')
}

/** @param {readonly string[]} paths @param {(path: string) => boolean} [isNonEmptyFile] */
export function missingReports(paths, isNonEmptyFile) {
  return runSync(missingReportsEffect(paths, isNonEmptyFile))
}

/**
 * @param {string} lane
 * @param {readonly string[]} paths
 * @param {(path: string) => boolean} [isNonEmptyFile]
 * @param {(message: string) => void} [log]
 */
export function reportsPresent(lane, paths, isNonEmptyFile, log = console.error) {
  return runSync(reportsPresentEffect(lane, paths, isNonEmptyFile, log))
}
