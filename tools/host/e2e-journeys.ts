import { mkdir, writeFile } from 'node:fs/promises'
import { dirname, resolve } from 'node:path'
import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.ts'
import { hostNative, runHostOperation } from './operation-effect.ts'
import { browserStep, waitForServerEffect } from './browser-lifecycle.ts'
import type { Browser, BrowserContext } from 'playwright'

type Journey = { journey: string; [key: string]: unknown }
type JourneyOptions = {
  root: string
  port: number
  baseUrl: string
  externalServer: boolean
  evidenceDirectory: string
  serverTimeoutMs: number
  signal?: AbortSignal
  launchBrowser: () => Promise<Browser>
  searchProducesAnswerWithEvidence: (context: BrowserContext) => Promise<Journey>
  openDocumentAndCopyCitation: (context: BrowserContext) => Promise<Journey>
  approveMemoryCandidate: (context: BrowserContext) => Promise<Journey>
  workspaceSelectionSurvivesReload: (context: BrowserContext) => Promise<Journey>
}

function journeysEffect(options: JourneyOptions) {
  const { root, port, baseUrl, externalServer, evidenceDirectory, serverTimeoutMs, launchBrowser } =
    options
  return Effect.scoped(
    Effect.gen(function* () {
      if (!externalServer)
        yield* Effect.forkScoped(
          runCiProcessEffect({
            command: 'bun',
            args: [
              'run',
              '--cwd',
              'apps/web',
              'preview',
              '--',
              '--host',
              '127.0.0.1',
              '--port',
              String(port),
              '--strictPort',
            ],
            cwd: root,
            timeoutMs: Infinity,
          })
        )
      yield* hostNative(() => mkdir(dirname(evidenceDirectory), { recursive: true }))
      yield* hostNative(() => mkdir(evidenceDirectory, { recursive: true }))
      const journeys: Journey[] = []
      const execute = Effect.gen(function* () {
        yield* waitForServerEffect(
          baseUrl,
          serverTimeoutMs,
          100,
          'e2e journeys server did not become ready'
        )
        const browser = yield* Effect.acquireRelease(
          hostNative(() => launchBrowser()),
          (owned) => Effect.promise(() => owned.close())
        )
        const contextOptions = {
          viewport: { width: 1440, height: 900 },
          reducedMotion: 'reduce' as const,
        }
        const context = yield* browserStep(browser, () => browser.newContext(contextOptions))
        journeys.push(
          yield* browserStep(browser, () => options.searchProducesAnswerWithEvidence(context))
        )
        journeys.push(
          yield* browserStep(browser, () => options.openDocumentAndCopyCitation(context))
        )
        const memoryContext = yield* browserStep(browser, () => browser.newContext(contextOptions))
        journeys.push(
          yield* browserStep(browser, () => options.approveMemoryCandidate(memoryContext))
        )
        const workspaceContext = yield* browserStep(browser, () =>
          browser.newContext(contextOptions)
        )
        journeys.push(
          yield* browserStep(browser, () =>
            options.workspaceSelectionSurvivesReload(workspaceContext)
          )
        )
        const evidence = {
          generated_at: new Date().toISOString(),
          base_url: baseUrl,
          journeys,
          passed: journeys.length === 4,
        }
        yield* hostNative(() =>
          writeFile(
            resolve(evidenceDirectory, 'e2e-journeys.json'),
            `${JSON.stringify(evidence, null, 2)}\n`
          )
        ).pipe(Effect.uninterruptible)
        yield* Effect.sync(() =>
          console.log(`e2e journeys passed: ${journeys.map((entry) => entry.journey).join(', ')}`)
        )
      })
      return yield* execute.pipe(
        Effect.catch((failure) =>
          Effect.gen(function* () {
            yield* hostNative(() =>
              writeFile(
                resolve(evidenceDirectory, 'e2e-journeys.json'),
                `${JSON.stringify({ error: String(failure.original), journeys }, null, 2)}\n`
              )
            ).pipe(Effect.uninterruptible)
            return yield* Effect.fail(failure)
          })
        )
      )
    })
  )
}
export function runE2EJourneys(options: JourneyOptions) {
  return runHostOperation(journeysEffect(options), { signal: options.signal })
}
