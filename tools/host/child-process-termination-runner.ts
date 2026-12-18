import { Effect } from 'effect'
import { createProcessTreeTerminatorEffect } from './child-process-termination.ts'

export function createProcessTreeTerminator<T>(options: {
  child: T
  signalTreeFn: (child: T, signal: NodeJS.Signals) => void
  setTimeoutFn?: typeof setTimeout
  clearTimeoutFn?: typeof clearTimeout
  gracePeriodMs?: number
}) {
  return Effect.runSync(createProcessTreeTerminatorEffect(options))
}
