import { createHash } from 'node:crypto'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { Effect } from 'effect'
import { browserStep } from './browser-lifecycle.ts'
import { canvasRead as readCapture } from './design-canvas-io.ts'
import { designCheckoutHead } from './design-checkout-head.ts'
import { hostNative, runHostOperation } from './operation-effect.ts'
import type { chromium } from 'playwright'

type Options = {
  appRoot: string
  output: string
  baseUrl: string
  executablePath: string
  fixturePath: URL
  chromium: typeof chromium
  signal?: AbortSignal
}
export function captureDesignTransient(options: Options) {
  const program = Effect.gen(function* () {
    const appHead = yield* hostNative((signal) => designCheckoutHead(options.appRoot, signal))
    const api = yield* hostNative(() => readFile(`${options.appRoot}/apps/web/src/api/api.ts`))
    const fixture = yield* hostNative(() => readFile(options.fixturePath))
    const manifest = yield* hostNative(() =>
      readFile(`${options.appRoot}/apps/web/package.json`, 'utf8')
    )
    const apiHash = createHash('sha256').update(api).digest('hex')
    const fixtureHash = createHash('sha256').update(fixture).digest('hex')
    const framework = JSON.parse(manifest).dependencies['@adea-ai/app-framework']
    yield* hostNative(() => mkdir(options.output))
    const results = yield* Effect.acquireUseRelease(
      hostNative(() =>
        options.chromium.launch({ executablePath: options.executablePath, headless: true })
      ),
      (browser) =>
        browserStep(browser, async (signal) => {
          const captures: (
            | {
                board: string
                fixture: string
                status: 'candidate'
                filename: string
                sha256: string
                viewport: { width: number; height: number }
                pageErrors: string[]
              }
            | {
                board: string
                fixture: string
                status: 'not-captured'
                reason: string
                pageErrors: string[]
              }
          )[] = []
          for (const [board, fixtureMode] of [
            ['GraphLoadingMore', 'delay'],
            ['GraphRetry', 'failure'],
          ]) {
            signal.throwIfAborted()
            const context = await browser.newContext({
              viewport: { width: 1440, height: 900 },
              reducedMotion: 'reduce',
            })
            try {
              await context.addInitScript((value: string | undefined) => {
                ;(globalThis as typeof globalThis & { b1GraphFixture?: string }).b1GraphFixture =
                  value
              }, fixtureMode)
              const page = await context.newPage()
              const errors: string[] = []
              page.on('pageerror', (error: { message: string }) => errors.push(error.message))
              try {
                await page.goto(`${options.baseUrl}/?demo=large&demo-state=configured`, {
                  waitUntil: 'domcontentloaded',
                })
                await page.locator('[data-m7-production-shell-ready]').waitFor({ timeout: 30000 })
                await page.getByRole('button', { name: 'Graph', exact: true }).click()
                await page.getByRole('button', { name: 'Load more nodes' }).click()
                if (fixtureMode === 'delay') {
                  const button = page.getByRole('button', { name: 'Loading more nodes…' })
                  await button.waitFor()
                  if (!(await button.isDisabled()))
                    throw new Error('Loading button is not disabled')
                } else {
                  await page.getByRole('button', { name: 'Retry graph' }).waitFor()
                  await page.getByText('Synthetic graph page failure').waitFor()
                }
                if (errors.length) throw new Error(`Page errors: ${errors.join('; ')}`)
                const filename = `${board}.png`
                await page.screenshot({ path: `${options.output}/${filename}` })
                captures.push({
                  board,
                  fixture: fixtureMode,
                  status: 'candidate',
                  filename,
                  sha256: createHash('sha256')
                    .update(await readCapture(`${options.output}/${filename}`, signal))
                    .digest('hex'),
                  viewport: { width: 1440, height: 900 },
                  pageErrors: errors,
                })
              } catch (error) {
                signal.throwIfAborted()
                captures.push({
                  board,
                  fixture: fixtureMode,
                  status: 'not-captured',
                  reason: error instanceof Error ? error.message : String(error),
                  pageErrors: errors,
                })
              }
            } finally {
              await context.close()
            }
          }
          signal.throwIfAborted()
          return { captures, version: browser.version() }
        }),
      (browser) =>
        Effect.promise(async () => {
          if (browser.isConnected()) await browser.close()
        })
    )
    yield* hostNative(() =>
      writeFile(
        `${options.output}/manifest.json`,
        `${JSON.stringify({ appHead, apiHash, fixtureHash, framework, browser: results.version, baseUrl: options.baseUrl, results: results.captures }, null, 2)}\n`
      )
    )
    return results.captures.some((result) => result.status !== 'candidate') ? 1 : 0
  })
  return runHostOperation(program, { signal: options.signal })
}
