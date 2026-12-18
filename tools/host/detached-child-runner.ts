import { Effect } from 'effect'
import { stopDetachedChildEffect } from './detached-child.ts'
import type { ChildProcess } from 'node:child_process'

export function stopDetachedChild(
  child: ChildProcess | undefined,
  options?: {
    platform?: NodeJS.Platform
    killProcess?: typeof process.kill
    gracePeriodMs?: number
  }
) {
  return Effect.runPromise(stopDetachedChildEffect(child, options))
}
