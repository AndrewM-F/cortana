import { Effect } from 'effect'
import { browserStep } from './browser-lifecycle.mjs'
import { hostNative, runHostOperation } from './operation-effect.mjs'

/**
 * @template A
 * @param {import('node:http').Server} server
 * @param {() => Promise<import('playwright').Browser>} launch
 * @param {(browser: import('playwright').Browser, origin: string, signal: AbortSignal) => Promise<A>} render
 * @param {AbortSignal} [signal]
 */
export function runCanvasRenderer(server, launch, render, signal) {
  const program = Effect.acquireUseRelease(
    hostNative(
      () =>
        new Promise((resolve, reject) => {
          server.once('error', reject)
          server.listen(0, '127.0.0.1', () => {
            server.off('error', reject)
            resolve(server)
          })
        })
    ),
    () =>
      Effect.gen(function* () {
        const address = server.address()
        if (!address || typeof address === 'string')
          throw new Error('Canvas server did not bind TCP')
        const origin = `http://127.0.0.1:${address.port}`
        return yield* Effect.acquireUseRelease(
          hostNative(launch),
          (browser) => browserStep(browser, (innerSignal) => render(browser, origin, innerSignal)),
          (browser) =>
            Effect.promise(async () => {
              if (browser.isConnected?.() !== false) await browser.close()
            })
        )
      }),
    () =>
      Effect.promise(
        () =>
          new Promise((resolve, reject) =>
            server.close((error) => (error ? reject(error) : resolve()))
          )
      )
  )
  return runHostOperation(program, { signal })
}
