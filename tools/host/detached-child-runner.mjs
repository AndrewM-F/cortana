import { Effect } from 'effect'
import { stopDetachedChildEffect } from './detached-child.mjs'

/**
 * @param {import('node:child_process').ChildProcess | undefined} child
 * @param {{ platform?: NodeJS.Platform, killProcess?: typeof process.kill, gracePeriodMs?: number }} [options]
 */
export function stopDetachedChild(child, options) {
  return Effect.runPromise(stopDetachedChildEffect(child, options))
}
