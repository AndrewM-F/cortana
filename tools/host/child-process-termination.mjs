import { Effect } from 'effect'

/**
 * @template T
 * @param {{child: T, signalTreeFn: (child: T, signal: NodeJS.Signals) => void, setTimeoutFn?: typeof setTimeout, clearTimeoutFn?: typeof clearTimeout, gracePeriodMs?: number}} options
 */
export function createProcessTreeTerminatorEffect({
  child,
  signalTreeFn,
  setTimeoutFn = setTimeout,
  clearTimeoutFn = clearTimeout,
  gracePeriodMs = 5_000,
}) {
  return Effect.sync(() => {
    let settled = false
    /** @type {ReturnType<typeof setTimeout> | null} */
    let escalationTimer = null
    const settleEffect = Effect.sync(() => {
      settled = true
      if (escalationTimer !== null) {
        clearTimeoutFn(escalationTimer)
        escalationTimer = null
      }
    })
    const terminateEffect = Effect.sync(() => {
      if (settled) return
      signalTreeFn(child, 'SIGTERM')
      // A synchronous close during SIGTERM must not leave a stale-PID timer.
      if (settled) return
      escalationTimer = setTimeoutFn(() => {
        escalationTimer = null
        if (!settled) signalTreeFn(child, 'SIGKILL')
      }, gracePeriodMs)
    })
    return {
      settleEffect,
      terminateEffect,
      settle: () => Effect.runSync(settleEffect),
      terminate: () => Effect.runSync(terminateEffect),
    }
  })
}
