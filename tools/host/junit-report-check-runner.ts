import { Cause, Effect, Exit, Option, Result } from 'effect'
import { existsSync, statSync } from 'node:fs'
import { missingReportsEffect, reportsPresentEffect } from './junit-report-check.ts'
import type { HostOperationFailure } from './operation-effect.ts'

function runSync<T>(effect: Effect.Effect<T, HostOperationFailure>): T {
  const result = Effect.runSyncExit(effect)
  if (Exit.isSuccess(result)) return result.value
  const failure = Cause.findErrorOption(result.cause)
  if (Option.isSome(failure)) throw failure.value.original
  const defect = Cause.findDefect(result.cause)
  if (Result.isSuccess(defect)) throw defect.success
  throw new Error('JUnit report check interrupted')
}

const nonEmptyFile = (path: string) => existsSync(path) && statSync(path).size > 0

export function missingReports(
  paths: readonly string[],
  isNonEmptyFile?: (path: string) => boolean
) {
  return runSync(missingReportsEffect(paths, isNonEmptyFile ?? nonEmptyFile))
}

export function reportsPresent(
  lane: string,
  paths: readonly string[],
  isNonEmptyFile?: (path: string) => boolean,
  log: (message: string) => void = console.error
) {
  return runSync(reportsPresentEffect(lane, paths, isNonEmptyFile ?? nonEmptyFile, log))
}
