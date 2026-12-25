import { afterEach, expect, test } from 'bun:test'
import { cleanup, render, screen } from '../test/render'
import { UtilityView } from './UtilityView'
import type { AnswerResponse } from '../types'

afterEach(cleanup)

for (const mode of ['rerank-fallback', 'lexical-fallback', 'incomplete'] as const) {
  test(`conversation utility explains ${mode} and preserves unrelated warnings`, async () => {
    const answer: AnswerResponse = {
      query: 'release status',
      answer: 'Evidence is limited.',
      evidence: [],
      plan: { queries: ['release status'], model_generated: false },
      mode: 'extractive',
      cached: false,
      latency_ms: 20,
      warnings: [
        'local model reranking unavailable; using local heuristic reranking',
        'Planner unavailable; using the original question.',
      ],
      degradation: {
        code: mode === 'rerank-fallback' ? 'reranker_unavailable' : 'answer_degraded',
        detail: 'local model reranking unavailable; using local heuristic reranking',
      },
      retrieval_mode: mode,
      retrieval_degraded: true,
    }
    render(() => (
      <UtilityView
        kind="conversations"
        status={null}
        query={answer.query}
        answer={answer}
        evidence={[]}
        loading={false}
        error=""
        contextBundle={null}
        contextLoading={false}
        contextError=""
        contextTokens={2000}
        onSearchFocus={() => {}}
        onRetrieveContext={() => {}}
        onOpenSettings={() => {}}
      />
    ))
    const friendly =
      mode === 'rerank-fallback'
        ? 'Model reranking unavailable. Showing hybrid search results.'
        : 'Model reranking unavailable. Showing retrieved results.'
    expect(await screen.findByText(friendly)).toBeTruthy()
    expect(screen.getAllByText(friendly)).toHaveLength(1)
    expect(
      screen.queryByText('local model reranking unavailable; using local heuristic reranking')
    ).toBeNull()
    expect(screen.getByText('Planner unavailable; using the original question.')).toBeTruthy()
    expect(
      screen.getByText(
        mode === 'incomplete'
          ? 'incomplete retrieval'
          : mode === 'rerank-fallback'
            ? 'rerank fallback'
            : 'lexical fallback'
      )
    ).toBeTruthy()
    if (mode !== 'rerank-fallback')
      expect(
        screen.getByText(
          mode === 'incomplete'
            ? 'Retrieval incomplete. Evidence may be partial.'
            : 'Semantic search unavailable. Showing exact-term matches.'
        )
      ).toBeTruthy()
  })
}
