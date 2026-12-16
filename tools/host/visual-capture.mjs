import { mkdir, writeFile } from 'node:fs/promises'
import { Effect } from 'effect'
import { browserStep } from './browser-lifecycle.mjs'
import { hostNative, runHostOperation } from './operation-effect.mjs'

/** @typedef {{output: string, signal?: AbortSignal, launchBrowser: () => Promise<import('playwright').Browser>, capture: (browser: import('playwright').Browser) => Promise<void>}} VisualCaptureOptions */

/** @param {VisualCaptureOptions} options */
export function runVisualCapture(options) {
  const program = Effect.scoped(
    Effect.gen(function* () {
      yield* hostNative(() => mkdir(options.output, { recursive: true }))
      const browser = yield* Effect.acquireRelease(
        hostNative(() => options.launchBrowser()),
        (owned) => Effect.promise(() => owned.close())
      )
      yield* browserStep(browser, () => options.capture(browser))
    })
  )
  return runHostOperation(program, { signal: options.signal })
}

/** @param {string} path @param {string} data */
export function writeVisualEvidence(path, data) {
  return runHostOperation(hostNative(() => writeFile(path, data)).pipe(Effect.uninterruptible))
}
