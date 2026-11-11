// State-checked synthetic Agent Tools and Conversations references from a fixture server.
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { resolve } from 'node:path'

const [appRootArg, baseUrl, outputArg, executablePath] = process.argv.slice(2)
if (!appRootArg || !baseUrl || !outputArg || !executablePath)
  throw new Error(
    'Usage: node utility.mjs <app-checkout> <fixture-server-url> <new-output-dir> <chromium>'
  )
const appRoot = resolve(appRootArg)
const output = resolve(outputArg)
const { chromium } = createRequire(`${appRoot}/package.json`)('playwright')
const appHead = execFileSync('git', ['rev-parse', 'HEAD'], {
  cwd: appRoot,
  encoding: 'utf8',
}).trim()
const framework = JSON.parse(await readFile(`${appRoot}/apps/web/package.json`, 'utf8'))
  .dependencies['@adea-ai/app-framework']
const apiHash = createHash('sha256')
  .update(await readFile(`${appRoot}/apps/web/src/api/api.ts`))
  .digest('hex')
const fixtureHash = createHash('sha256')
  .update(await readFile(new URL('./knowledge-fixture-plugin.mjs', import.meta.url)))
  .digest('hex')
await mkdir(output)
const browser = await chromium.launch({ executablePath, headless: true })
const cases = [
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
const results = []
try {
  for (const [board, width, height, state] of cases) {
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
        globalThis.b1KnowledgeFixture = selectedFixture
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
    const errors = []
    page.on('pageerror', (error) => errors.push(error.message))
    try {
      await page.goto(`${baseUrl}/?demo=1&demo-state=configured`, {
        waitUntil: 'domcontentloaded',
        timeout: 30000,
      })
      await page.locator('[data-m7-production-shell-ready]').waitFor({ timeout: 20000 })
      const open = async (name) => {
        if (width < 800) await page.getByRole('button', { name: 'Toggle navigation' }).click()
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
        if (state === 'conversations-empty') await page.getByText('No conversation yet').waitFor()
        else if (state === 'conversations-searching')
          await page.getByText('Searching the brain').waitFor()
        else if (state === 'conversations-failure')
          await page.getByText('The brain is unreachable').waitFor()
        else {
          await page.getByText('Current conversation').waitFor()
          if (state === 'conversations-warning')
            await page.getByText('Synthetic retrieval warning').waitFor()
        }
      } else {
        await open('Agent tools')
        if (state === 'context-empty') await page.getByText('No context generated yet').waitFor()
        else {
          await page.getByRole('button', { name: 'Retrieve context', exact: true }).click()
          if (state === 'context-delay')
            await page.getByText('Retrieving context', { exact: true }).waitFor()
          else if (state === 'context-failure')
            await page.getByText('Synthetic context retrieval failure').waitFor()
          else {
            const copy = page.getByRole('button', { name: 'Copy MCP-equivalent context' })
            await copy.waitFor()
            if (state === 'context-warning')
              await page.getByText('Synthetic retrieval warning').waitFor()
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
          .update(await readFile(`${output}/${filename}`))
          .digest('hex'),
        viewport: { width, height },
        fixture,
        pageErrors: errors,
      })
    } catch (error) {
      results.push({
        board,
        status: 'not-captured',
        reason: error.message,
        viewport: { width, height },
        fixture,
        pageErrors: errors,
      })
    } finally {
      await context.close()
    }
  }
} finally {
  await browser.close()
}
await writeFile(
  `${output}/manifest.json`,
  `${JSON.stringify({ appHead, apiHash, fixtureHash, framework, browser: browser.version(), baseUrl, results }, null, 2)}\n`
)
if (results.some((result) => result.status !== 'candidate')) process.exitCode = 1
