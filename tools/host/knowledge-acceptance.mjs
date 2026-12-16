import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { resolve } from 'node:path'
import { Effect } from 'effect'
import { browserStep, waitForServerEffect } from './browser-lifecycle.mjs'
import { runCiProcessEffect } from './ci-process.mjs'
import { hostNative, runHostOperation } from './operation-effect.mjs'

/** @param {string} path */
export function readAcceptanceVersion(path) {
  return runHostOperation(hostNative(() => readFile(path, 'utf8')))
}

/** @typedef {{root: string, port: number, baseUrl: string, packagedWebDirectory?: string, externalServer: boolean, serverMode: string, evidenceDirectory: string, signal?: AbortSignal, launchBrowser: () => Promise<import('playwright').Browser>, capture: (browser: import('playwright').Browser) => Promise<string>, failureEvidence: (error: unknown) => string}} AcceptanceOptions */

/** @param {AcceptanceOptions} options */
export function runKnowledgeAcceptance(options) {
  const report = (/** @type {string} */ text) =>
    hostNative(() => writeFile(resolve(options.evidenceDirectory, 'report.json'), text)).pipe(
      Effect.uninterruptible
    )
  const program = Effect.scoped(
    Effect.gen(function* () {
      yield* hostNative(() => mkdir(options.evidenceDirectory, { recursive: true }))
      const run = Effect.gen(function* () {
        if (options.packagedWebDirectory || !options.externalServer) {
          const command = options.packagedWebDirectory ? process.execPath : 'bun'
          const args = options.packagedWebDirectory
            ? [
                resolve(options.root, 'scripts/desktop/static-web-server.mjs'),
                '--directory',
                options.packagedWebDirectory,
                '--address',
                '127.0.0.1',
                '--port',
                String(options.port),
              ]
            : [
                'run',
                '--cwd',
                'apps/web',
                options.serverMode,
                '--',
                '--host',
                '127.0.0.1',
                '--port',
                String(options.port),
                '--strictPort',
              ]
          yield* Effect.forkScoped(
            runCiProcessEffect({ command, args, cwd: options.root, timeoutMs: Infinity })
          )
        }
        yield* waitForServerEffect(
          options.baseUrl,
          30_000,
          100,
          'knowledge accessibility server did not become ready'
        )
        const browser = yield* Effect.acquireRelease(
          hostNative(() => options.launchBrowser()),
          (owned) => Effect.promise(() => owned.close())
        )
        const evidence = yield* browserStep(browser, () => options.capture(browser))
        yield* report(evidence)
        yield* Effect.sync(() =>
          console.log(`knowledge accessibility acceptance passed: ${options.evidenceDirectory}`)
        )
      })
      yield* run.pipe(
        Effect.catch((failure) =>
          Effect.gen(function* () {
            yield* report(options.failureEvidence(failure.original))
            return yield* Effect.fail(failure)
          })
        )
      )
    })
  )
  return runHostOperation(program, { signal: options.signal })
}
