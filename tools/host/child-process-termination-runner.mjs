import { Effect } from 'effect'
import { createProcessTreeTerminatorEffect } from './child-process-termination.mjs'

/**
 * @template T
 * @param {{child: T, signalTreeFn: (child: T, signal: NodeJS.Signals) => void, setTimeoutFn?: typeof setTimeout, clearTimeoutFn?: typeof clearTimeout, gracePeriodMs?: number}} options
 */
export function createProcessTreeTerminator(options) {
  return Effect.runSync(createProcessTreeTerminatorEffect(options))
}
