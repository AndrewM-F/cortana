import { test } from 'node:test'
import assert from 'node:assert/strict'
import { knowledgeFixturePlugin } from './knowledge-fixture-plugin.ts'

test('document fixture is serve-only and fails closed on a changed or ambiguous boundary', () => {
  const plugin = knowledgeFixturePlugin()
  const marker = '      metadata: {},\n      acl: [],\n      ...relations,\n      truncated: false,'
  const documentMarker =
    'export async function getDocument(id: string, signal?: AbortSignal): Promise<BrainDocument> {\n  if (isDemoMode) {'
  const answerMarker = '): Promise<AnswerResponse> {\n  if (isDemoMode) {'
  const answerFields =
    "      mode: 'synthesized',\n      cached: false,\n      latency_ms: 184,\n      warnings: [],"
  const statusMarker = "  if (isDemoMode) return (await import('../demo/demo')).demoStatus"
  const documentsMarker = '): Promise<BrainDocumentPage> {\n  if (isDemoMode) {'
  const contextMarker = '): Promise<ContextBundle> {\n  if (isDemoMode) {'
  const contextFields = '      context,\n      evidence,\n      metrics: {'
  const source = `${documentMarker}\n${answerMarker}\n${marker}\n${answerFields}\n${statusMarker}\n${documentsMarker}\n${contextMarker}\n${contextFields}`
  assert.equal(plugin.apply, 'serve')
  assert.equal(plugin.transform(marker, '/app/unrelated.ts'), null)
  assert.throws(
    () => plugin.transform('unexpected', '/app/apps/web/src/api/api.ts'),
    /injection point changed/
  )
  assert.throws(
    () => plugin.transform(marker + marker, '/app/apps/web/src/api/api.ts'),
    /injection point changed/
  )
  const code = plugin.transform(source, '/app/apps/web/src/api/api.ts').code
  assert.match(code, /b1KnowledgeFixture === 'metadata'/)
  assert.match(code, /b1KnowledgeFixture === 'truncated'/)
  assert.match(code, /b1KnowledgeFixture === 'document-loading'/)
  assert.match(code, /b1KnowledgeFixture === 'searching'/)
  assert.match(code, /b1KnowledgeFixture === 'extractive'/)
  assert.match(code, /b1KnowledgeFixture === 'degraded'/)
  assert.match(code, /b1KnowledgeFixture === 'memories'/)
  assert.match(code, /b1KnowledgeFixture === 'offline'/)
  assert.match(code, /b1KnowledgeFixture === 'context-delay'/)
  assert.match(code, /b1KnowledgeFixture === 'context-failure'/)
  assert.match(code, /b1KnowledgeFixture === 'context-warning'/)
  assert.match(code, /b1KnowledgeFixture === 'answer-failure'/)
  const clickMarker = 'open: () => (isDesktopApp ? openSourceLink : undefined),'
  assert.throws(
    () =>
      plugin.transform(clickMarker + clickMarker, '/app/apps/web/src/components/DocumentViews.tsx'),
    /Source-link fixture boundary changed/
  )
  const views = plugin.transform(clickMarker, '/app/apps/web/src/components/DocumentViews.tsx').code
  assert.equal(views.split("b1KnowledgeFixture === 'source-error'").length, 2)
})
