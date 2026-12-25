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
export function captureDesignUtility(options: Options) {
  const program = Effect.gen(function* () {
    const { appRoot, output, baseUrl, executablePath, chromium } = options
    const appHead = yield* hostNative((signal) => designCheckoutHead(appRoot, signal))
    const packageJson = yield* hostNative(() =>
      readFile(`${appRoot}/apps/web/package.json`, 'utf8')
    )
    const framework = JSON.parse(packageJson).dependencies['@adea-ai/app-framework']
    const api = yield* hostNative(() => readFile(`${appRoot}/apps/web/src/api/api.ts`))
    const fixtureBytes = yield* hostNative(() => readFile(options.fixturePath))
    const apiHash = createHash('sha256').update(api).digest('hex')
    const fixtureHash = createHash('sha256').update(fixtureBytes).digest('hex')
    yield* hostNative(() => mkdir(output))
    const captured = yield* Effect.acquireUseRelease(
      hostNative(() => chromium.launch({ executablePath, headless: true })),
      (browser) =>
        browserStep(browser, async (signal) => {
          const cases: [string, number, number, string][] = [
            ['ConversationsEmpty', 1440, 900, 'conversations-empty'],
            ['Conversations', 1440, 900, 'conversations'],
            ['ConversationsFallback', 1440, 900, 'conversations-warning'],
            ['ConversationsSearching', 1440, 900, 'conversations-searching'],
            ['ConversationsUnreachable', 1440, 900, 'conversations-failure'],
            ['AgentToolsEmpty', 1440, 900, 'context-empty'],
            ['AgentTools', 1440, 900, 'context'],
            ['AgentToolsCopied', 1440, 900, 'context-copy'],
            ['AgentToolsCopyError', 1440, 900, 'context-copy-error'],
            ['AgentToolsError', 1440, 900, 'context-failure'],
            ['AgentToolsRetrieving', 1440, 900, 'context-delay'],
            ['AgentToolsWarning', 1440, 900, 'context-warning'],
            ['PhoneConversations', 390, 915, 'conversations'],
            ['PhoneAgentToolsEmpty', 390, 844, 'context-empty'],
            ['PhoneAgentTools', 390, 1300, 'context'],
          ]
          const results: Array<Record<string, unknown>> = []
          for (const [board, width, height, state] of cases) {
            signal.throwIfAborted()
            const fixture =
              state === 'conversations-warning'
                ? 'degraded'
                : state === 'conversations-searching'
                  ? 'searching'
                  : state === 'conversations-failure'
                    ? 'answer-failure'
                    : state
            const context = await browser.newContext({
              viewport: { width, height },
              reducedMotion: 'reduce',
            })
            await context.addInitScript(
              ({ fixture: selectedFixture, state: selectedState }) => {
                ;(
                  globalThis as typeof globalThis & { b1KnowledgeFixture?: string }
                ).b1KnowledgeFixture = selectedFixture
                if (selectedState === 'context-copy' || selectedState === 'context-copy-error') {
                  Object.defineProperty(navigator, 'clipboard', {
                    configurable: true,
                    value: {
                      writeText: async () => {
                        if (selectedState === 'context-copy-error')
                          throw new Error('Synthetic clipboard failure')
                      },
                    },
                  })
                }
              },
              { fixture, state }
            )
            const page = await context.newPage()
            page.setDefaultTimeout(6000)
            const errors: string[] = []
            page.on('pageerror', (error: { message: string }) => errors.push(error.message))
            try {
              await page.goto(`${baseUrl}/?demo=1&demo-state=configured`, {
                waitUntil: 'domcontentloaded',
                timeout: 30000,
              })
              await page.locator('[data-m7-production-shell-ready]').waitFor({ timeout: 20000 })
              const open = async (name: string) => {
                if (width < 800)
                  await page.getByRole('button', { name: 'Toggle navigation' }).click()
                await page.getByRole('button', { name, exact: true }).click()
              }
              if (!['conversations-empty', 'context-empty'].includes(state)) {
                await page.getByRole('button', { name: 'Search and reflect' }).click()
                const input = page.getByRole('textbox', { name: 'Search your knowledge' })
                await input.fill('How do releases work?')
                await input.press('Enter')
                if (state === 'conversations-searching')
                  await page.getByText('Searching your brain', { exact: true }).waitFor()
                else if (state === 'conversations-failure')
                  await page.getByText('Synthetic answer failure').waitFor()
                else await page.getByText('Evidence brief', { exact: false }).first().waitFor()
              }
              if (state.startsWith('conversations')) {
                await open('Conversations')
                if (state === 'conversations-empty')
                  await page.getByText('No conversation yet').waitFor()
                else if (state === 'conversations-searching')
                  await page.getByText('Searching the brain').waitFor()
                else if (state === 'conversations-failure')
                  await page.getByText('The brain is unreachable').waitFor()
                else {
                  await page.getByText('Current conversation').waitFor()
                  if (state === 'conversations-warning')
                    await page
                      .getByText('Synthetic retrieval warning')
                      .filter({ visible: true })
                      .first()
                      .waitFor()
                }
              } else {
                await open('Agent tools')
                if (state === 'context-empty')
                  await page.getByText('No context generated yet').waitFor()
                else {
                  await page.getByRole('button', { name: 'Retrieve context', exact: true }).click()
                  if (state === 'context-delay')
                    await page.getByText('Retrieving context', { exact: true }).waitFor()
                  else if (state === 'context-failure')
                    await page
                      .getByText('Synthetic context retrieval failure')
                      .filter({ visible: true })
                      .first()
                      .waitFor()
                  else {
                    const copy = page.getByRole('button', { name: 'Copy MCP-equivalent context' })
                    await copy.waitFor()
                    if (state === 'context-warning')
                      await page
                        .getByText('Synthetic retrieval warning')
                        .filter({ visible: true })
                        .first()
                        .waitFor()
                    if (state === 'context-copy') {
                      await copy.click()
                      await page.getByText('Context copied', { exact: true }).waitFor()
                    }
                    if (state === 'context-copy-error') {
                      await copy.click()
                      await page.getByText('Synthetic clipboard failure').waitFor()
                    }
                  }
                }
              }
              if (errors.length) throw new Error(`Page errors: ${errors.join('; ')}`)
              const filename = `${board}.png`
              await page.screenshot({ path: `${output}/${filename}` })
              results.push({
                board,
                status: 'candidate',
                filename,
                sha256: createHash('sha256')
                  .update(await readCapture(`${output}/${filename}`, signal))
                  .digest('hex'),
                viewport: { width, height },
                fixture,
                pageErrors: errors,
              })
            } catch (error) {
              signal.throwIfAborted()
              results.push({
                board,
                status: 'not-captured',
                reason: error instanceof Error ? error.message : String(error),
                viewport: { width, height },
                fixture,
                pageErrors: errors,
              })
            } finally {
              await context.close()
            }
          }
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
        `${JSON.stringify({ appHead, apiHash, fixtureHash, framework, browser: captured.version, baseUrl, results: captured.results }, null, 2)}\n`
      )
    )
    return captured.results.some((result) => result.status !== 'candidate') ? 1 : 0
  })
  return runHostOperation(program, { signal: options.signal })
}
