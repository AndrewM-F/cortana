import { createHash } from 'node:crypto'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { Effect } from 'effect'
import { browserStep } from './browser-lifecycle.mjs'
import { canvasRead as readCapture } from './design-canvas-io.mjs'
import { designCheckoutHead } from './design-checkout-head.mjs'
import { hostNative, runHostOperation } from './operation-effect.mjs'

/** @typedef {{appRoot: string, output: string, baseUrl: string, executablePath: string, selectedBoard?: string, settingsFixture: URL, modelFixture: URL, modelData: URL, chromium: typeof import('playwright').chromium, signal?: AbortSignal}} Options */
/** @param {Options} options */
export function captureDesignSettings(options) {
  const program = Effect.gen(function* () {
    const { appRoot, output, baseUrl, executablePath, chromium, selectedBoard } = options
    const appHead = yield* hostNative((signal) => designCheckoutHead(appRoot, signal))
    const packageJson = yield* hostNative(() =>
      readFile(`${appRoot}/apps/web/package.json`, 'utf8')
    )
    const framework = JSON.parse(packageJson).dependencies['@adea-ai/app-framework']
    const fixtureBytes = yield* hostNative(() => readFile(options.settingsFixture))
    const fixtureHash = createHash('sha256').update(fixtureBytes).digest('hex')
    const modelPlugin = yield* hostNative(() => readFile(options.modelFixture))
    const modelData = yield* hostNative(() => readFile(options.modelData))
    const modelFixtureHash = createHash('sha256')
      .update(modelPlugin)
      .update(modelData)
      .digest('hex')
    const inputFiles = [
      'api/api.ts',
      'components/SettingsView.tsx',
      'components/settings/LocalModelSetup.tsx',
      'demo/demoDesktop.ts',
      'sourceJobs.ts',
    ]
    const inputHashes = Object.fromEntries(
      yield* Effect.forEach(inputFiles, (file) =>
        hostNative(() => readFile(`${appRoot}/apps/web/src/${file}`)).pipe(
          Effect.map((bytes) => [file, createHash('sha256').update(bytes).digest('hex')])
        )
      )
    )
    yield* hostNative(() => mkdir(output))
    const captured = yield* Effect.acquireUseRelease(
      hostNative(() => chromium.launch({ executablePath, headless: true })),
      (browser) =>
        browserStep(browser, async (signal) => {
          /** @type {[string, number, string][]} */
          const cases = [
            ['SetWorkspaces', 900, 'workspaces'],
            ['SetWorkspacesOverride', 900, 'workspace-override'],
            ['SetAccess', 900, 'access'],
            ['SetIngestion', 900, 'ingestion'],
            ['SetEmbedding', 930, 'embedding'],
            ['SetEmbeddingModels', 970, 'embedding-models'],
            ['SetEmbeddingModelsError', 1001, 'embedding-error'],
            ['SetEmbeddingGuidedEntry', 930, 'embedding-guided-entry'],
            ['SetEmbeddingGuidedPair', 1050, 'embedding-guided-pair'],
            ['SetEmbeddingGuidedInstall', 1050, 'embedding-guided-install'],
            ['SetEmbeddingGuidedDownload', 1050, 'embedding-guided-cancel'],
            ['SetEmbeddingGuidedCancelled', 1050, 'embedding-guided-cancel'],
            ['SetEmbeddingGuidedVerified', 1050, 'embedding-guided-verified'],
            ['SetEmbeddingGuidedActivate', 1050, 'embedding-guided-confirm'],
            ['SetEmbeddingGuidedConflict', 1050, 'embedding-guided-conflict'],
            ['SetEmbeddingGuidedConfigured', 1050, 'embedding-guided-success'],
            ['SetEmbeddingGuidedServices', 1050, 'embedding-guided-success'],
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

          /** @type {Array<Record<string, unknown>>} */
          const results = []
          if (
            selectedBoard &&
            selectedBoard !== '--guided' &&
            !cases.some(([board]) => board === selectedBoard)
          )
            throw new Error('Unknown board')
          const selected = cases.filter(([board, , fixture]) =>
            selectedBoard === '--guided'
              ? fixture.startsWith('embedding-guided-')
              : selectedBoard
                ? board === selectedBoard
                : !fixture.startsWith('embedding-guided-')
          )
          for (const [board, height, fixture] of selected) {
            signal.throwIfAborted()
            const context = await browser.newContext({
              viewport: { width: 1440, height },
              reducedMotion: 'reduce',
            })
            await context.addInitScript((value) => {
              ;/** @type {typeof globalThis & { b1SettingsFixture?: string }} */ (
                globalThis
              ).b1SettingsFixture = value
              if (value === 'workspace-override')
                localStorage.setItem(
                  'cortana.workspace-themes.v1',
                  JSON.stringify({ work: 'nord' })
                )
            }, fixture)
            await context.route('https://**/*', async (route) => {
              await route.abort()
            })
            const page = await context.newPage()
            page.setDefaultTimeout(6000)
            /** @type {string[]} */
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
              if (fixture.startsWith('embedding-guided-')) await checkGuidedSetup(page, board)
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
                  .update(await readCapture(`${output}/${filename}`, signal))
                  .digest('hex'),
                viewport: { width: 1440, height },
                fixture,
                pageErrors: errors,
              })
            } catch (error) {
              signal.throwIfAborted()
              results.push({
                board,
                status: 'not-captured',
                reason: error instanceof Error ? error.message : String(error),
                viewport: { width: 1440, height },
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
        `${JSON.stringify({ appHead, framework, fixtureHash, modelFixtureHash, inputHashes, browser: captured.version, baseUrl, results: captured.results }, null, 2)}\n`
      )
    )
    return captured.results.some((result) => result.status !== 'candidate') ? 1 : 0
  })
  return runHostOperation(program, { signal: options.signal })
}

/** @param {import('playwright').Page} page @param {string} board */
async function checkGuidedSetup(page, board) {
  await page.getByRole('heading', { name: 'Set up local models' }).waitFor()
  const discover = page.getByRole('button', { name: 'Check recommended models' })
  await discover.waitFor()
  if (board === 'SetEmbeddingGuidedEntry') return
  await discover.click()
  await page.getByText('Apple Silicon · 8192 MiB available memory', { exact: true }).waitFor()
  const pair = page
    .getByRole('button', { name: /Qwen\/Qwen3/ })
    .filter({ hasText: 'CPU embedding' })
  await pair.click()
  if ((await pair.getAttribute('aria-pressed')) !== 'true') throw new Error('Pair selection failed')
  await page.getByRole('button', { name: 'Embedding license' }).waitFor()
  await page.getByRole('button', { name: 'Reranker license' }).waitFor()
  if (board === 'SetEmbeddingGuidedPair') return
  await page.getByRole('button', { name: 'Install selected pair' }).click()
  const dialog = page.getByRole('alertdialog')
  await dialog.getByText(/Install the pinned local runtimes and download/).waitFor()
  if (board === 'SetEmbeddingGuidedInstall') return
  await dialog.getByRole('button', { name: 'Continue' }).click()
  if (board === 'SetEmbeddingGuidedDownload' || board === 'SetEmbeddingGuidedCancelled') {
    await page.getByText(/Downloading and verifying Qwen/).waitFor()
    const cancel = page.getByRole('button', { name: 'Cancel current job' })
    await cancel.waitFor()
    if (board === 'SetEmbeddingGuidedCancelled') {
      await cancel.click()
      await page.getByRole('alert').filter({ hasText: 'Model download cancelled.' }).waitFor()
    }
    return
  }
  await page.getByText('Both models are verified and ready to activate.').waitFor()
  if (board === 'SetEmbeddingGuidedVerified') return
  await page.getByRole('button', { name: 'Activate local models' }).click()
  if (board === 'SetEmbeddingGuidedConflict') {
    await page
      .getByRole('alert')
      .filter({ hasText: 'The selected embedding model conflicts' })
      .waitFor()
    return
  }
  await dialog
    .getByText('Activate these verified local models for embedding and reranking?')
    .waitFor()
  if (board === 'SetEmbeddingGuidedActivate') return
  await dialog.getByRole('button', { name: 'Continue' }).click()
  await page.getByText(/Local models are configured/).waitFor()
  const services = page.getByRole('button', { name: 'Open Services' })
  await services.waitFor()
  if (board === 'SetEmbeddingGuidedServices') {
    await services.click()
    await page.getByRole('tab', { name: 'Services', exact: true, selected: true }).waitFor()
  }
}
