// Opt-in dev-only fixture: retain demo behavior except the selected document fields.
export function knowledgeFixturePlugin() {
  const marker = '      metadata: {},\n      acl: [],\n      ...relations,\n      truncated: false,'
  return {
    name: 'b1-live-knowledge-fixture',
    apply: 'serve',
    enforce: 'pre',
    transform(code, id) {
      if (id.split('?')[0].endsWith('/apps/web/src/components/DocumentViews.tsx')) {
        const clickMarker = 'open: () => (isDesktopApp ? openSourceLink : undefined),'
        if (code.split(clickMarker).length !== 2)
          throw new Error('Source-link fixture boundary changed')
        const replacement =
          "open: () => (isDesktopApp || (globalThis as typeof globalThis & { b1KnowledgeFixture?: string }).b1KnowledgeFixture === 'source-error' ? openSourceLink : undefined),"
        return { code: code.replace(clickMarker, replacement), map: null }
      }
      if (!id.split('?')[0].endsWith('/apps/web/src/api/api.ts')) return null
      if (code.split(marker).length !== 2)
        throw new Error('Knowledge fixture injection point changed')
      const documentMarker =
        'export async function getDocument(id: string, signal?: AbortSignal): Promise<BrainDocument> {\n  if (isDemoMode) {'
      const answerMarker = '): Promise<AnswerResponse> {\n  if (isDemoMode) {'
      const answerFields =
        "      mode: 'synthesized',\n      cached: false,\n      latency_ms: 184,\n      warnings: [],"
      const statusMarker = "  if (isDemoMode) return (await import('../demo/demo')).demoStatus"
      const documentsMarker = '): Promise<BrainDocumentPage> {\n  if (isDemoMode) {'
      const contextMarker = '): Promise<ContextBundle> {\n  if (isDemoMode) {'
      const contextFields = '      context,\n      evidence,\n      metrics: {'
      if (code.split(documentMarker).length !== 2 || code.split(answerMarker).length !== 2)
        throw new Error('Knowledge fixture request boundary changed')
      if (code.split(answerFields).length !== 2)
        throw new Error('Knowledge answer fixture boundary changed')
      if (code.split(statusMarker).length !== 2 || code.split(documentsMarker).length !== 2)
        throw new Error('Knowledge offline fixture boundary changed')
      if (code.split(contextMarker).length !== 2 || code.split(contextFields).length !== 2)
        throw new Error('Context fixture boundary changed')
      const fixtureType =
        '(globalThis as typeof globalThis & { b1KnowledgeFixture?: string }).b1KnowledgeFixture'
      const withDelays = code
        .replace(
          contextMarker,
          `${contextMarker}\n    if (${fixtureType} === 'context-delay') await new Promise<void>(() => {})\n    if (${fixtureType} === 'context-failure') throw new Error('Synthetic context retrieval failure')`
        )
        .replace(
          contextFields,
          `      context,\n      evidence,\n      retrieval_warning: ${fixtureType} === 'context-warning' ? 'Synthetic retrieval warning' : undefined,\n      metrics: {`
        )
        .replace(
          statusMarker,
          `  if (isDemoMode && ${fixtureType} === 'offline') throw new Error('Synthetic status failure')\n${statusMarker}`
        )
        .replace(
          documentsMarker,
          `${documentsMarker}\n    if (${fixtureType} === 'offline') throw new Error('Synthetic document list failure')`
        )
        .replace(
          documentMarker,
          `${documentMarker}\n    if (${fixtureType} === 'document-loading') await new Promise<void>(() => {})`
        )
        .replace(
          answerMarker,
          `${answerMarker}\n    if (${fixtureType} === 'searching') await new Promise<void>(() => {})\n    if (${fixtureType} === 'answer-failure') throw new Error('Synthetic answer failure')`
        )
        .replace(
          answerFields,
          `      mode: ${fixtureType} === 'extractive' ? 'extractive' : 'synthesized',
      cached: false,
      latency_ms: 184,
      warnings: ${fixtureType} === 'degraded' ? ['Synthetic retrieval warning'] : [],
      retrieval_degraded: ${fixtureType} === 'degraded',
      memories: ${fixtureType} === 'memories' ? [{ id: 'fixture-memory', kind: 'fact', project: 'work', title: 'Synthetic release memory', content: 'Check the release gates.', confidence: 1, importance: 1, updated_at: '2026-07-01T00:00:00Z' }] : [],`
        )
      return {
        code: withDelays.replace(
          marker,
          `      metadata: (globalThis as typeof globalThis & { b1KnowledgeFixture?: string }).b1KnowledgeFixture === 'metadata' ? { origin: 'synthetic fixture' } : {},
      acl: [],
      ...relations,
      truncated: (globalThis as typeof globalThis & { b1KnowledgeFixture?: string }).b1KnowledgeFixture === 'truncated',`
        ),
        map: null,
      }
    },
  }
}
