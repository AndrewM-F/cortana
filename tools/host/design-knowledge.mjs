import { createHash } from 'node:crypto'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { Effect } from 'effect'
import { browserStep } from './browser-lifecycle.mjs'
import { canvasRead as readCapture } from './design-canvas-io.mjs'
import { designCheckoutHead } from './design-checkout-head.mjs'
import { hostNative, runHostOperation } from './operation-effect.mjs'

/** @typedef {{appRoot: string, output: string, baseUrl: string, executablePath: string, fixtureMode?: string, fixturePath: URL, chromium: typeof import('playwright').chromium, signal?: AbortSignal}} Options */
/** @param {Options} options */
export function captureDesignKnowledge(options) {
  const program = Effect.gen(function* () {
    const { appRoot, output, baseUrl, executablePath, chromium, fixtureMode } = options
    const appHead = yield* hostNative((signal) => designCheckoutHead(appRoot, signal))
    const packageJson = yield* hostNative(() =>
      readFile(`${appRoot}/apps/web/package.json`, 'utf8')
    )
    const framework = JSON.parse(packageJson).dependencies['@adea-ai/app-framework']
    const index = yield* hostNative(() => readFile(`${appRoot}/apps/web/dist/index.html`))
    const indexSha256 = createHash('sha256').update(index).digest('hex')
    if (fixtureMode && fixtureMode !== '--fixture') throw new Error('Only --fixture is supported')
    const fixtureBytes = fixtureMode ? yield* hostNative(() => readFile(options.fixturePath)) : null
    const fixtureHash = fixtureBytes
      ? createHash('sha256').update(fixtureBytes).digest('hex')
      : null
    const inputFiles = ['api/api.ts', 'components/Workspace.tsx']
    const fixtureInputs = fixtureMode
      ? Object.fromEntries(
          yield* Effect.forEach(inputFiles, (file) =>
            hostNative(() => readFile(`${appRoot}/apps/web/src/${file}`)).pipe(
              Effect.map((bytes) => [file, createHash('sha256').update(bytes).digest('hex')])
            )
          )
        )
      : null
    yield* hostNative(() => mkdir(output))
    const captured = yield* Effect.acquireUseRelease(
      hostNative(() => chromium.launch({ executablePath, headless: true })),
      (browser) =>
        browserStep(browser, async (signal) => {
          /** @type {[string, number, number, string][]} */
          const cases = [
            ['KnowledgeEmpty', 1440, 900, 'empty'],
            ['KnowledgeAnswer', 1440, 900, 'answer'],
            ['KnowledgeAnswerExtractive', 1440, 1233, 'extractive'],
            ['KnowledgeAnswerDegraded', 1440, 1420, 'degraded'],
            ['KnowledgeAnswerMemories', 1440, 1458, 'memories'],
            ['KnowledgeEvidence', 1440, 900, 'evidence'],
            ['KnowledgeTimeline', 1440, 900, 'timeline'],
            ['KnowledgeDocument', 1440, 900, 'document'],
            ['KnowledgeDocumentMetadata', 1440, 900, 'metadata'],
            ['KnowledgeDocumentTruncated', 1440, 900, 'truncated'],
            ['KnowledgeDocumentOpening', 1440, 900, 'document-loading'],
            ['KnowledgeSearching', 1440, 900, 'searching'],
            ['KnowledgeOffline', 1440, 900, 'offline'],
            ['KnowledgeReflection', 1440, 1010, 'reflection'],
            ['KnowledgeDocumentRelations', 1440, 900, 'relations'],
            ['KnowledgeDocumentSourceError', 1440, 900, 'document-source-error'],
            ['KnowledgeEvidenceSourceError', 1440, 900, 'evidence-source-error'],
            ['SidebarCollapsed', 1440, 900, 'collapsed'],
            ['PhoneAnswer', 390, 1514, 'answer'],
            ['PhoneDocument', 390, 844, 'document'],
            ['Tablet768Answer', 768, 1024, 'answer'],
            ['Narrow800Answer', 800, 900, 'answer'],
          ]
          /** @type {Array<Record<string, unknown>>} */
          const results = []
          for (const [board, width, height, state] of cases.filter((entry) =>
            fixtureMode
              ? [
                  'metadata',
                  'truncated',
                  'document-loading',
                  'searching',
                  'extractive',
                  'degraded',
                  'memories',
                  'offline',
                  'reflection',
                  'document-source-error',
                  'evidence-source-error',
                ].includes(entry[3])
              : ![
                  'metadata',
                  'truncated',
                  'document-loading',
                  'searching',
                  'extractive',
                  'degraded',
                  'memories',
                  'offline',
                  'reflection',
                  'document-source-error',
                  'evidence-source-error',
                ].includes(entry[3])
          )) {
            signal.throwIfAborted()
            const context = await browser.newContext({
              viewport: { width, height },
              reducedMotion: 'reduce',
            })
            await context.route('https://example.test/**', async (route) => {
              await route.abort()
            })
            if (fixtureMode)
              await context.addInitScript(
                (value) => {
                  ;/** @type {typeof globalThis & { b1KnowledgeFixture?: string }} */ (
                    globalThis
                  ).b1KnowledgeFixture = value
                },
                state.endsWith('source-error') ? 'source-error' : state
              )
            if (state === 'reflection') {
              await context.route('**/v1/memory/reflect', async (route) => {
                await route.fulfill({
                  json: {
                    contract_version: 'memory-reflection.v1',
                    request_digest: 'synthetic',
                    status: 'completed',
                    objective: 'How do releases work?',
                    project: 'work',
                    memory_revision: 1,
                    privacy_scope_digest: 'synthetic',
                    provider: {
                      policy: 'deterministic-only',
                      selected: 'deterministic',
                      status: 'succeeded',
                    },
                    claims: [
                      {
                        text: 'Synthetic reflection: assign a rollback owner.',
                        supporting_memory_ids: ['fixture-memory'],
                        supporting_evidence_ids: [],
                      },
                    ],
                    patterns: [],
                    tensions: [],
                    recommendations: [],
                    chronology: [],
                    proposed_candidates: [],
                    derived_representations: [],
                    memory_relations: [],
                    evidence_ids: [],
                    metrics: {
                      memories_considered: 1,
                      memories_included: 1,
                      evidence_considered: 0,
                      evidence_included: 0,
                      estimated_tokens: 24,
                      canonical_memory_mutated: false,
                    },
                  },
                })
              })
            }
            const page = await context.newPage()
            page.setDefaultTimeout(6000)
            /** @type {string[]} */
            const errors = []
            page.on('pageerror', (error) => errors.push(error.message))
            page.on('popup', () => errors.push('Unexpected popup'))
            try {
              const response = await page.goto(`${baseUrl}/?demo=1&demo-state=configured`, {
                waitUntil: 'domcontentloaded',
                timeout: 30000,
              })
              if (
                !response ||
                (!fixtureMode &&
                  createHash('sha256')
                    .update(await response.body())
                    .digest('hex') !== indexSha256)
              )
                throw new Error('Served app index differs from the specified checkout build')
              await page.locator('[data-m7-production-shell-ready]').waitFor({ timeout: 20000 })
              if (width < 800) await page.getByRole('button', { name: 'Toggle navigation' }).click()
              await page.getByRole('button', { name: 'Knowledge', exact: true }).click()
              if (state === 'offline') {
                await page.getByRole('button', { name: 'Retry documents' }).waitFor()
                await page.getByText('Index offline', { exact: true }).waitFor()
              } else if (state === 'empty') {
                await page.getByText('Choose a document', { exact: true }).waitFor()
              } else {
                await page.getByRole('button', { name: 'Search and reflect' }).click()
                const query = page.getByRole('textbox', { name: 'Search your knowledge' })
                await query.fill('How do releases work?')
                if (state === 'reflection') {
                  await page.getByRole('button', { name: 'Reflect on this objective' }).click()
                  await page.getByText('Synthetic reflection: assign a rollback owner.').waitFor()
                } else {
                  await query.press('Enter')
                  if (state === 'searching') {
                    await page.getByText('Searching your brain', { exact: true }).waitFor()
                  } else {
                    const answer = page.getByRole('tab', { name: 'Answer' }).first()
                    await answer.waitFor()
                    if ((await answer.getAttribute('aria-selected')) !== 'true')
                      throw new Error('Answer tab not selected')
                    await page.getByText('Evidence brief', { exact: false }).first().waitFor()
                    if (state === 'extractive')
                      await page.getByText(/Extractive mode keeps citations stable/).waitFor()
                    if (state === 'degraded') {
                      await page.getByText('Synthetic retrieval warning').waitFor()
                      await page
                        .getByText(/Embedding retrieval is temporarily unavailable/)
                        .waitFor()
                    }
                    if (state === 'memories')
                      await page
                        .getByRole('region', { name: 'Native agent memory' })
                        .getByText('Synthetic release memory')
                        .waitFor()
                    if (state === 'collapsed') {
                      await page.getByRole('button', { name: 'Collapse sidebar' }).click()
                      await page.getByRole('button', { name: 'Expand sidebar' }).waitFor()
                    }
                    if (state === 'evidence' || state === 'evidence-source-error') {
                      const tab = page.getByRole('tab', { name: /Evidence/ }).first()
                      await tab.click()
                      if ((await tab.getAttribute('aria-selected')) !== 'true')
                        throw new Error('Evidence tab not selected')
                      await page
                        .getByRole('heading', { name: 'How do releases work?', level: 1 })
                        .waitFor()
                      if (state === 'evidence-source-error') {
                        await page.getByRole('link', { name: 'Open original source' }).click()
                        await page
                          .getByRole('alert')
                          .getByText(/Cortana could not open the original source/)
                          .waitFor()
                      }
                    }
                    if (
                      [
                        'timeline',
                        'document',
                        'metadata',
                        'relations',
                        'truncated',
                        'document-loading',
                        'document-source-error',
                      ].includes(state)
                    ) {
                      const tab = page.getByRole('tab', { name: 'Timeline' }).first()
                      await tab.click()
                      await page.locator('.timeline-view').waitFor()
                      if (
                        state === 'timeline' &&
                        (await tab.getAttribute('aria-selected')) !== 'true'
                      )
                        throw new Error('Timeline tab not selected')
                      if (state !== 'timeline') {
                        if (width < 800) {
                          await page.getByRole('button', { name: 'Actions' }).click()
                          await page
                            .getByRole('menuitem', { name: 'Open sources' })
                            .dispatchEvent('keydown', { key: 'Enter' })
                          await page
                            .getByRole('dialog', { name: 'Sources and documents' })
                            .getByRole('option')
                            .first()
                            .click()
                        } else if (state === 'relations') {
                          await page.getByRole('option', { name: /Deployment playbook/ }).click()
                        } else {
                          await page.getByRole('option').first().click()
                        }
                        if (state === 'document-loading') {
                          await page.getByText('Opening document', { exact: true }).waitFor()
                        } else {
                          await page.locator('.canonical-document').waitFor()
                          if (
                            (await page
                              .getByRole('tab', { name: 'Document' })
                              .first()
                              .getAttribute('aria-selected')) !== 'true'
                          )
                            throw new Error('Document tab not selected')
                          if (state === 'metadata') {
                            await page.getByRole('button', { name: /^Metadata \(/ }).click()
                            await page.getByLabel('Document metadata').waitFor()
                          }
                          if (state === 'truncated')
                            await page
                              .getByText(/safely truncated at the desktop display limit/)
                              .waitFor()
                          if (state === 'document-source-error') {
                            await page.getByRole('link', { name: 'Open original source' }).click()
                            await page
                              .getByRole('alert')
                              .getByText(/Cortana could not open the original source/)
                              .waitFor()
                          }
                          if (state === 'relations') {
                            await page.getByText('Backlinks', { exact: true }).waitFor()
                            await page.getByText('Surrounding documents', { exact: true }).waitFor()
                          }
                        }
                      }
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
                pageErrors: errors,
              })
            } catch (error) {
              signal.throwIfAborted()
              results.push({
                board,
                status: 'not-captured',
                reason: error instanceof Error ? error.message : String(error),
                viewport: { width, height },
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
        `${JSON.stringify({ appHead, framework, indexSha256: fixtureMode ? null : indexSha256, fixtureHash, fixtureInputs, browser: captured.version, baseUrl, results: captured.results }, null, 2)}\n`
      )
    )
    return captured.results.some((result) => result.status !== 'candidate') ? 1 : 0
  })
  return runHostOperation(program, { signal: options.signal })
}
