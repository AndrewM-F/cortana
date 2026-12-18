import { mkdir, writeFile } from 'node:fs/promises'
import { Effect } from 'effect'
import { browserStep } from './browser-lifecycle.ts'
import { hostNative, runHostOperation } from './operation-effect.ts'
import type { Browser } from 'playwright'

type VisualCaptureOptions = {
  output: string
  signal?: AbortSignal
  launchBrowser: () => Promise<Browser>
  capture: (browser: Browser) => Promise<void>
}

export function runVisualCapture(options: VisualCaptureOptions) {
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

export function writeVisualEvidence(path: string, data: string) {
  return runHostOperation(hostNative(() => writeFile(path, data)).pipe(Effect.uninterruptible))
}
