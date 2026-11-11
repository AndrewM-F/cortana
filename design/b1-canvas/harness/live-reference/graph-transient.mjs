// Run only against the opt-in live-app fixture server, never against canvas boards.
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { resolve } from 'node:path'

const [appRootArg, baseUrl, outputArg, executablePath] = process.argv.slice(2)
if (!appRootArg || !baseUrl || !outputArg || !executablePath) {
  throw new Error(
    'Usage: node graph-transient.mjs <app-checkout> <fixture-server-url> <new-output-dir> <chromium>'
  )
}
const appRoot = resolve(appRootArg)
const output = resolve(outputArg)
const { chromium } = createRequire(`${appRoot}/package.json`)('playwright')
const appHead = execFileSync('git', ['rev-parse', 'HEAD'], {
  cwd: appRoot,
  encoding: 'utf8',
}).trim()
const apiHash = createHash('sha256')
  .update(await readFile(`${appRoot}/apps/web/src/api/api.ts`))
  .digest('hex')
const fixtureHash = createHash('sha256')
  .update(await readFile(new URL('./graph-fixture-plugin.mjs', import.meta.url)))
  .digest('hex')
const framework = JSON.parse(await readFile(`${appRoot}/apps/web/package.json`, 'utf8'))
  .dependencies['@adea-ai/app-framework']
await mkdir(output)
const browser = await chromium.launch({ executablePath, headless: true })
const results = []
try {
  for (const [board, fixture] of [
    ['GraphLoadingMore', 'delay'],
    ['GraphRetry', 'failure'],
  ]) {
    const context = await browser.newContext({
      viewport: { width: 1440, height: 900 },
      reducedMotion: 'reduce',
    })
    await context.addInitScript((value) => {
      globalThis.b1GraphFixture = value
    }, fixture)
    const page = await context.newPage()
    const errors = []
    page.on('pageerror', (error) => errors.push(error.message))
    try {
      await page.goto(`${baseUrl}/?demo=large&demo-state=configured`, {
        waitUntil: 'domcontentloaded',
      })
      await page.locator('[data-m7-production-shell-ready]').waitFor({ timeout: 30000 })
      await page.getByRole('button', { name: 'Graph', exact: true }).click()
      await page.getByRole('button', { name: 'Load more nodes' }).click()
      if (fixture === 'delay') {
        const button = page.getByRole('button', { name: 'Loading more nodes…' })
        await button.waitFor()
        if (!(await button.isDisabled())) throw new Error('Loading button is not disabled')
      } else {
        await page.getByRole('button', { name: 'Retry graph' }).waitFor()
        await page.getByText('Synthetic graph page failure').waitFor()
      }
      if (errors.length) throw new Error(`Page errors: ${errors.join('; ')}`)
      const filename = `${board}.png`
      await page.screenshot({ path: `${output}/${filename}` })
      results.push({
        board,
        fixture,
        status: 'candidate',
        filename,
        sha256: createHash('sha256')
          .update(await readFile(`${output}/${filename}`))
          .digest('hex'),
        viewport: { width: 1440, height: 900 },
        pageErrors: errors,
      })
    } catch (error) {
      results.push({
        board,
        fixture,
        status: 'not-captured',
        reason: error.message,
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
