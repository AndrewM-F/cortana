// Synthetic demo settings only; never connects accounts, saves settings or starts jobs.
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { resolve } from 'node:path'

const [appRootArg, baseUrl, outputArg, executablePath, selectedBoard] = process.argv.slice(2)
if (!appRootArg || !baseUrl || !outputArg || !executablePath)
  throw new Error(
    'Usage: node settings.mjs <app-checkout> <fixture-server-url> <new-output-dir> <chromium>'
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
const fixtureHash = createHash('sha256')
  .update(await readFile(new URL('./settings-fixture-plugin.mjs', import.meta.url)))
  .digest('hex')
const inputHashes = Object.fromEntries(
  await Promise.all(
    ['api/api.ts', 'demo/demoDesktop.ts', 'sourceJobs.ts'].map(async (file) => [
      file,
      createHash('sha256')
        .update(await readFile(`${appRoot}/apps/web/src/${file}`))
        .digest('hex'),
    ])
  )
)
await mkdir(output)
const browser = await chromium.launch({ executablePath, headless: true })
const cases = [
  ['SetWorkspaces', 900, 'workspaces'],
  ['SetWorkspacesOverride', 900, 'workspace-override'],
  ['SetAccess', 900, 'access'],
  ['SetIngestion', 900, 'ingestion'],
  ['SetEmbedding', 930, 'embedding'],
  ['SetEmbeddingModels', 970, 'embedding-models'],
  ['SetEmbeddingModelsError', 1001, 'embedding-error'],
  ['SetQuery', 1149, 'query'],
  ['SetQueryRefreshing', 1149, 'query-refresh'],
  ['SetQueryKey', 1149, 'query-key'],
  ['SetSources', 900, 'sources'],
  ['SetSourcesEmpty', 900, 'sources-empty'],
  ['SetSourcesWorkspaceEmpty', 900, 'sources-workspace-empty'],
  ['SetSourcesAdvanced', 1487, 'sources-advanced'],
  ['SetSourcesDiscord', 2229, 'sources-discord'],
  ['SetSourcesJobRunning', 1010, 'sources-job'],
  ['SetSourcesLegacy', 900, 'sources-legacy'],
  ['SetSourcesAddProvider', 900, 'sources-add-provider'],
  ['SetSourcesExternal', 900, 'sources-external'],
]
const results = []
try {
  if (selectedBoard && !cases.some(([board]) => board === selectedBoard))
    throw new Error('Unknown board')
  for (const [board, height, fixture] of cases.filter(
    ([name]) => !selectedBoard || name === selectedBoard
  )) {
    const context = await browser.newContext({
      viewport: { width: 1440, height },
      reducedMotion: 'reduce',
    })
    await context.addInitScript((value) => {
      globalThis.b1SettingsFixture = value
      if (value === 'workspace-override')
        localStorage.setItem('cortana.workspace-themes.v1', JSON.stringify({ work: 'nord' }))
    }, fixture)
    await context.route('https://**/*', async (route) => {
      await route.abort()
    })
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
      await page.getByRole('button', { name: 'User settings' }).click()
      await page.getByRole('menuitem', { name: /^Settings\b/ }).click()
      await page.getByRole('heading', { name: 'Settings', exact: true }).waitFor()
      const section = fixture.startsWith('sources')
        ? 'Sources'
        : fixture.startsWith('workspace')
          ? 'Workspaces'
          : fixture === 'access'
            ? 'Access'
            : fixture.startsWith('query')
              ? 'Query'
              : fixture.startsWith('embedding')
                ? 'Embedding'
                : 'Ingestion'
      await page.getByRole('tab', { name: section, exact: true }).click()
      const heading =
        section === 'Sources'
          ? 'Ingestion sources'
          : section === 'Access'
            ? 'Agent access'
            : section === 'Ingestion'
              ? 'Ingestion safety budgets'
              : section === 'Query'
                ? 'Query and answer model'
                : section === 'Embedding'
                  ? 'Embedding model'
                  : 'Workspaces'
      await page.getByRole('heading', { name: heading, exact: true }).waitFor()
      if (fixture === 'query-refresh') {
        const button = page.getByRole('button', {
          name: 'Refresh Query and answer model models from provider',
        })
        await button.click()
        if (!(await button.isDisabled()))
          throw new Error('Model refresh did not enter a disabled loading state')
      }
      if (fixture === 'query-key') {
        const input = page.getByPlaceholder('CORTANA_PROVIDER_API_KEY')
        await input.fill('CORTANA_SYNTHETIC_KEY')
        if ((await input.inputValue()) !== 'CORTANA_SYNTHETIC_KEY')
          throw new Error('Synthetic variable name not set')
      }
      if (fixture === 'embedding-models' || fixture === 'embedding-error') {
        await page
          .getByRole('button', { name: 'Refresh Embedding model models from provider' })
          .click()
        if (fixture === 'embedding-models')
          await page.getByText(/1 model advertised by the provider/).waitFor()
        else await page.getByText('Synthetic model refresh failure').waitFor()
      }
      if (fixture === 'workspace-override')
        await page.getByText(/Overrides the device default/).waitFor()
      if (fixture === 'sources-empty')
        await page.getByText('No sources configured', { exact: true }).waitFor()
      if (fixture === 'sources-workspace-empty') {
        await page.getByRole('tab', { name: /^Personal/ }).click()
        await page.getByText('No sources in Personal', { exact: true }).waitFor()
      }
      if (fixture === 'sources-advanced' || fixture === 'sources-discord')
        await page
          .getByRole('button', { name: /Advanced source settings/ })
          .first()
          .click()
      if (fixture === 'sources-discord') {
        await page.getByRole('button', { name: 'Discover channels' }).click()
        await page.getByText(/synthetic-release · text/).waitFor()
      }
      if (fixture === 'sources-job')
        await page.getByText('Synthetic validation running').first().waitFor()
      if (fixture === 'sources-legacy') {
        await page.getByRole('tab', { name: /Needs assignment/ }).click()
        await page.getByText(/This source uses the legacy/).waitFor()
      }
      if (fixture === 'sources-external')
        await page.getByText(/This external command is managed in the TOML file/).waitFor()
      if (fixture === 'sources-add-provider') {
        await page.getByRole('button', { name: 'Add source', exact: true }).click()
        await page.getByRole('dialog', { name: 'Choose a source type' }).waitFor()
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
        viewport: { width: 1440, height },
        fixture,
        pageErrors: errors,
      })
    } catch (error) {
      results.push({
        board,
        status: 'not-captured',
        reason: error.message,
        viewport: { width: 1440, height },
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
  `${JSON.stringify({ appHead, framework, fixtureHash, inputHashes, browser: browser.version(), baseUrl, results }, null, 2)}\n`
)
if (results.some((result) => result.status !== 'candidate')) process.exitCode = 1
