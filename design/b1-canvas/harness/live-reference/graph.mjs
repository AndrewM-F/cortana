// Capture live demo-app states only. This does not load or render canvas boards.
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { resolve } from 'node:path'

const [appRootArg, baseUrl, outputArg, executablePath] = process.argv.slice(2)
if (!appRootArg || !baseUrl || !outputArg || !executablePath) {
  throw new Error(
    'Usage: node graph.mjs <app-checkout> <demo-base-url> <new-output-dir> <chromium>'
  )
}
const appRoot = resolve(appRootArg)
const output = resolve(outputArg)
const { chromium } = createRequire(`${appRoot}/package.json`)('playwright')
const appHead = execFileSync('git', ['rev-parse', 'HEAD'], {
  cwd: appRoot,
  encoding: 'utf8',
}).trim()
const framework = JSON.parse(await readFile(`${appRoot}/apps/web/package.json`, 'utf8'))
  .dependencies['@adea-ai/app-framework']
const builtIndex = await readFile(`${appRoot}/apps/web/dist/index.html`)
const indexSha256 = createHash('sha256').update(builtIndex).digest('hex')
// Refuse existing output to avoid mixing or overwriting evidence from earlier runs.
await mkdir(output)
const browser = await chromium.launch({ executablePath, headless: true })
const results = []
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
  const context = await browser.newContext({ viewport: { width, height }, reducedMotion: 'reduce' })
  const page = await context.newPage()
  page.setDefaultTimeout(5000)
  const errors = []
  page.on('pageerror', (error) => errors.push(error.message))
  try {
    const response = await page.goto(`${baseUrl}/?demo=${demo}&demo-state=configured`, {
      waitUntil: 'domcontentloaded',
    })
    if (!response || response.status() !== 200) throw new Error('Demo app did not return HTTP 200')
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
      .update(await readFile(`${output}/${filename}`))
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
    results.push({
      board: name,
      status: 'not-captured',
      reason: String(error.message),
      viewport: { width, height },
      demo,
      pageErrors: errors,
    })
  } finally {
    await context.close()
  }
}
try {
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
      await p.getByRole('searchbox', { name: 'Filter graph nodes' }).fill('no-such-demo-node-zzzz')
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
} finally {
  await browser.close()
}
await writeFile(
  `${output}/manifest.json`,
  `${JSON.stringify({ appHead, framework, indexSha256, browser: browser.version(), baseUrl, results }, null, 2)}\n`
)
if (results.some((result) => result.status !== 'candidate')) process.exitCode = 1
