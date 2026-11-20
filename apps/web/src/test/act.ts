import { flush } from 'solid-js'

// Microtask turns an async act() gives the promise chains its callback
// settled: an app handler awaiting the same promise, its `.then`/`.finally`
// hops, and Solid's own scheduled flush. Turns, not a timer, so act() also
// works under fake timers.
const SETTLE_TURNS = 20

// The React act() shape over Solid 2: run the callback, then flush() so its
// writes are committed before the test asserts. A synchronous callback is
// flushed before act returns. An async one is awaited, its follow-on promise
// chains are given SETTLE_TURNS microtask turns to run, and it is flushed
// again, as React's act drains the work it started.
export function act(callback?: () => unknown): Promise<void> {
  const outcome = callback?.()
  flush()
  if (outcome && typeof (outcome as PromiseLike<unknown>).then === 'function') {
    return settle(outcome as PromiseLike<unknown>)
  }
  return Promise.resolve()
}

async function settle(outcome: PromiseLike<unknown>) {
  await outcome
  for (let turn = 0; turn < SETTLE_TURNS; turn += 1) await Promise.resolve()
  flush()
}
