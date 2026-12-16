import { mkdir, writeFile } from 'node:fs/promises'
import { resolve } from 'node:path'
import { Effect } from 'effect'
import { browserStep, waitForServerEffect } from './browser-lifecycle.mjs'
import { runCiProcessEffect } from './ci-process.mjs'
import { hostNative, runHostOperation } from './operation-effect.mjs'

/** @typedef {{verdict: string, [key: string]: unknown}} Receipt */
/** @typedef {{root: string, port: number, url: string, externalServer: boolean, evidenceDirectory: string, signal?: AbortSignal, launchBrowser: () => Promise<import('playwright').Browser>, collect: (browser: import('playwright').Browser, signal: AbortSignal) => Promise<Receipt>}} GraphOptions */

/** @param {GraphOptions} options */
function graphMapPerfEffect(options) {
  return Effect.scoped(
    Effect.gen(function* () {
      yield* hostNative(() => mkdir(options.evidenceDirectory, { recursive: true }))
      if (!options.externalServer)
        yield* Effect.forkScoped(
          runCiProcessEffect({
            command: 'bun',
            args: [
              'run',
              '--cwd',
              'apps/web',
              'dev',
              '--',
              '--host',
              '127.0.0.1',
              '--port',
              String(options.port),
            ],
            cwd: options.root,
            timeoutMs: Infinity,
          })
        )
      yield* waitForServerEffect(options.url, 60_000, 200, 'web server did not become ready')
      const browser = yield* Effect.acquireRelease(
        hostNative(() => options.launchBrowser()),
        (owned) => Effect.promise(() => owned.close())
      )
      const receipt = yield* browserStep(browser, (signal) => options.collect(browser, signal))
      yield* hostNative(() =>
        writeFile(
          resolve(options.evidenceDirectory, 'graph-map-perf.json'),
          `${JSON.stringify(receipt, null, 2)}\n`
        )
      ).pipe(Effect.uninterruptible)
      yield* Effect.sync(() => console.log(JSON.stringify(receipt, null, 2)))
      return receipt.verdict === 'fail' ? 1 : 0
    })
  )
}

/** @param {GraphOptions} options */
export function runGraphMapPerf(options) {
  return runHostOperation(graphMapPerfEffect(options), { signal: options.signal })
}
