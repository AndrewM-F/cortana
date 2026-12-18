import { Effect } from 'effect'
import { HostOperationFailure, hostSync, timeoutPreservingDefects } from './operation-effect.ts'
import { withPublicationResponse } from './publication-http.ts'
import type { Browser } from 'playwright'

/** Close the browser to unblock interrupted Playwright work, then await its settlement. */
export function browserStep<A>(
  browser: Browser,
  operation: (signal: AbortSignal) => Promise<A>
): Effect.Effect<A, HostOperationFailure> {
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

export function waitForServerEffect(
  url: string,
  timeoutMs: number,
  intervalMs: number,
  message: string
) {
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
