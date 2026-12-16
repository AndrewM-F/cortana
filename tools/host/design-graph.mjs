import { createHash } from 'node:crypto'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { Effect } from 'effect'
import { browserStep } from './browser-lifecycle.mjs'
import { canvasRead as readCapture } from './design-canvas-io.mjs'
import { designCheckoutHead } from './design-checkout-head.mjs'
import { hostNative, runHostOperation } from './operation-effect.mjs'

/** @typedef {{appRoot: string, output: string, baseUrl: string, executablePath: string, chromium: typeof import('playwright').chromium, signal?: AbortSignal}} Options */
/** @param {Options} options */
export function captureDesignGraph(options) {
  const program = Effect.gen(function* () {
    const { appRoot, output, baseUrl, executablePath, chromium } = options
    const appHead = yield* hostNative((signal) => designCheckoutHead(appRoot, signal))
    const packageJson = yield* hostNative(() =>
      readFile(`${appRoot}/apps/web/package.json`, 'utf8')
    )
    const framework = JSON.parse(packageJson).dependencies['@adea-ai/app-framework']
    const builtIndex = yield* hostNative(() => readFile(`${appRoot}/apps/web/dist/index.html`))
    const indexSha256 = createHash('sha256').update(builtIndex).digest('hex')
    yield* hostNative(() => mkdir(output))
    const captured = yield* Effect.acquireUseRelease(
      hostNative(() => chromium.launch({ executablePath, headless: true })),
      (browser) =>
        browserStep(browser, async (signal) => {
          /** @type {Array<Record<string, unknown>>} */
          const results = []
          /** @param {string} name @param {{width?: number, height?: number, demo?: string, beforeGraph?: (page: import('playwright').Page) => Promise<void>, action?: (page: import('playwright').Page) => Promise<void>}} [settings] */
          async function capture(
            name,
            {
              width = 1440,
              height = 900,
              demo = '1',
              beforeGraph = async () => {},
              action = async () => {},
            } = {}
          ) {
            signal.throwIfAborted()
            const context = await browser.newContext({
              viewport: { width, height },
              reducedMotion: 'reduce',
            })
            /** @type {string[]} */
            const errors = []
            try {
              const page = await context.newPage()
              page.setDefaultTimeout(5000)
              page.on('pageerror', (error) => errors.push(error.message))
              const response = await page.goto(`${baseUrl}/?demo=${demo}&demo-state=configured`, {
                waitUntil: 'domcontentloaded',
              })
              if (!response || response.status() !== 200)
                throw new Error('Demo app did not return HTTP 200')
              if (
                createHash('sha256')
                  .update(await response.body())
                  .digest('hex') !== indexSha256
              ) {
                throw new Error('Served app index differs from the specified checkout build')
              }
              await page.locator('[data-m7-production-shell-ready]').waitFor({ timeout: 20000 })
              await beforeGraph(page)
              if (width < 800) await page.getByRole('button', { name: 'Toggle navigation' }).click()
              await page.getByRole('button', { name: 'Graph', exact: true }).click()
              await page.locator('.graph-view').waitFor()
              await action(page)
              if (errors.length) throw new Error(`Page errors: ${errors.join('; ')}`)
              const filename = `${name}.png`
              await page.screenshot({ path: `${output}/${filename}` })
              const sha256 = createHash('sha256')
                .update(await readCapture(`${output}/${filename}`, signal))
                .digest('hex')
              results.push({
                board: name,
                status: 'candidate',
                filename,
                sha256,
                viewport: { width, height },
                demo,
                pageErrors: errors,
              })
            } catch (error) {
              signal.throwIfAborted()
              results.push({
                board: name,
                status: 'not-captured',
                reason: error instanceof Error ? error.message : String(error),
                viewport: { width, height },
                demo,
                pageErrors: errors,
              })
            } finally {
              await context.close()
            }
          }
          await capture('Graph', {
            action: async (p) => {
              if ((await p.locator('.graph-toolbar select').count()) !== 3)
                throw new Error('Expected three graph filters')
            },
          })
          await capture('GraphFocused', {
            action: async (p) => {
              await p
                .getByRole('button', { name: /^Open document:/ })
                .first()
                .click()
              const panel = p.getByRole('complementary', { name: 'Selected graph node' })
              await panel.getByRole('button', { name: 'Expand one-hop relationships' }).click()
              await p.getByRole('button', { name: 'Return to graph overview' }).waitFor()
            },
          })
          await capture('GraphPinned', {
            action: async (p) => {
              await p
                .getByRole('button', { name: /^Open document:/ })
                .first()
                .click()
              const panel = p.getByRole('complementary', { name: 'Selected graph node' })
              await panel.getByRole('button', { name: 'Pin node' }).click()
              await panel.getByRole('button', { name: 'Unpin node' }).waitFor()
            },
          })
          await capture('GraphLoadMore', {
            demo: 'large',
            action: async (p) => {
              await p.getByRole('button', { name: 'Load more nodes' }).waitFor()
            },
          })
          await capture('GraphNoMatch', {
            action: async (p) => {
              await p
                .getByRole('searchbox', { name: 'Filter graph nodes' })
                .fill('no-such-demo-node-zzzz')
              await p.getByText('No matching graph nodes').waitFor()
            },
          })
          await capture('GraphShowMore', {
            demo: 'large',
            beforeGraph: async (p) => {
              await p.getByRole('textbox', { name: 'Filter documents' }).fill('000')
              await p.waitForTimeout(600)
            },
            action: async (p) => {
              await p.getByRole('button', { name: 'Show more nodes' }).waitFor()
            },
          })
          await capture('PhoneGraph', {
            width: 390,
            height: 844,
            action: async (p) => {
              await p.locator('.graph-view[data-compact]').waitFor()
            },
          })
          await capture('PhoneGraphSelected', {
            width: 390,
            height: 1110,
            action: async (p) => {
              await p.locator('.graph-view[data-compact]').waitFor()
              await p
                .getByRole('button', { name: /^Open document:/ })
                .first()
                .click()
              await p.getByRole('complementary', { name: 'Selected graph node' }).waitFor()
            },
          })
          signal.throwIfAborted()
          return { results, version: browser.version() }
        }),
      (browser) =>
        Effect.promise(async () => {
          if (browser.isConnected()) await browser.close()
        })
    )
    yield* hostNative(() =>
      writeFile(
        `${output}/manifest.json`,
        `${JSON.stringify({ appHead, framework, indexSha256, browser: captured.version, baseUrl, results: captured.results }, null, 2)}\n`
      )
    )
    return captured.results.some((result) => result.status !== 'candidate') ? 1 : 0
  })
  return runHostOperation(program, { signal: options.signal })
}
