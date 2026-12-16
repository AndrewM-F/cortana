import { Effect } from 'effect'
import { HostOperationFailure, hostSync, timeoutPreservingDefects } from './operation-effect.mjs'
import { withPublicationResponse } from './publication-http.mjs'

/** Close the browser to unblock interrupted Playwright work, then await its settlement.
 * @template A
 * @param {import('playwright').Browser} browser
 * @param {(signal: AbortSignal) => Promise<A>} operation
 * @returns {Effect.Effect<A, HostOperationFailure>}
 */
export function browserStep(browser, operation) {
  return Effect.callback((resume, signal) => {
    const running = Promise.resolve().then(() => operation(signal))
    void running.then(
      (value) => resume(Effect.succeed(value)),
      (error) => resume(Effect.fail(new HostOperationFailure(error)))
    )
    return Effect.promise(async () => {
      const [closed] = await Promise.allSettled([
        Promise.resolve().then(() => browser.close()),
        running,
      ])
      if (closed.status === 'rejected') throw closed.reason
    })
  })
}

/** @param {string} url @param {number} timeoutMs @param {number} intervalMs @param {string} message */
export function waitForServerEffect(url, timeoutMs, intervalMs, message) {
  const poll = Effect.gen(function* () {
    while (true) {
      const ready = yield* withPublicationResponse(
        url,
        { redirect: 'follow' },
        (response) => Effect.succeed(response.ok),
        { timeoutMs }
      ).pipe(Effect.catch(() => Effect.succeed(false)))
      if (ready) return
      yield* Effect.sleep(intervalMs)
    }
  })
  return timeoutPreservingDefects(poll, {
    duration: timeoutMs,
    orElse: () =>
      hostSync(() => {
        throw new Error(message)
      }),
  })
}
