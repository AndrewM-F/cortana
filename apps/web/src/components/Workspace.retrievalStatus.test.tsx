import { afterEach, expect, test } from 'bun:test'
import { cleanup, render, screen } from '../test/render'
import { Workspace } from './Workspace'
import type { AnswerResponse } from '../types'

afterEach(cleanup)

function renderAnswer(
  retrievalMode: NonNullable<AnswerResponse['retrieval_mode']>,
  overrides: Partial<AnswerResponse> = {}
) {
  const answer: AnswerResponse = {
    query: 'release status',
    answer: 'Evidence is limited.',
    evidence: [],
    plan: { queries: ['release status'], model_generated: false },
    mode: 'extractive',
    cached: false,
    latency_ms: 20,
    warnings:
      retrievalMode === 'rerank-fallback'
        ? [
            'local model reranking unavailable; using local heuristic reranking',
            'Planner unavailable; using the original question.',
          ]
        : [],
    degradation:
      retrievalMode === 'rerank-fallback'
        ? {
            code: 'reranker_unavailable',
            detail: 'local model reranking unavailable; using local heuristic reranking',
          }
        : null,
    retrieval_mode: retrievalMode,
    retrieval_degraded: true,
    ...overrides,
  }
  render(() => (
    <Workspace
      query={answer.query}
      answer={answer}
      reflection={null}
      evidence={[]}
      selected={0}
      loading={false}
      error=""
      document={null}
      documentLoading={false}
      graph={null}
      graphLoading={false}
      graphError=""
      tab="answer"
      onTabChange={() => {}}
      onSelect={() => {}}
      onSelectDocument={() => {}}
      onRetry={() => {}}
    />
  ))
}

test('incomplete retrieval does not claim lexical search was used', async () => {
  renderAnswer('incomplete')
  // The answer view loads on demand, so wait for it.
  expect(await screen.findByText('incomplete retrieval')).toBeTruthy()
  expect(screen.getByText('Retrieval incomplete. Evidence may be partial.')).toBeTruthy()
  expect(screen.queryByText('lexical fallback')).toBeNull()
})

test('lexical fallback still describes exact-term evidence', async () => {
  renderAnswer('lexical-fallback')
  // The answer view loads on demand, so wait for it.
  expect(await screen.findByText('lexical fallback')).toBeTruthy()
  expect(screen.getByText('Semantic search unavailable. Showing exact-term matches.')).toBeTruthy()
  expect(screen.queryByText('incomplete retrieval')).toBeNull()
})

test('reranker fallback preserves the distinction from unavailable semantic search', async () => {
  renderAnswer('rerank-fallback')
  expect(await screen.findByText('rerank fallback')).toBeTruthy()
  expect(
    screen.queryByText('local model reranking unavailable; using local heuristic reranking')
  ).toBeNull()
  expect(screen.getByText('Planner unavailable; using the original question.')).toBeTruthy()
  expect(
    screen.getByText('Model reranking unavailable. Showing hybrid search results.')
  ).toBeTruthy()
  expect(screen.queryByText('lexical fallback')).toBeNull()
  expect(screen.queryByText('Semantic search unavailable. Showing exact-term matches.')).toBeNull()
})

for (const mode of ['lexical-fallback', 'incomplete'] as const) {
  test(`${mode} also explains model reranking failure once`, async () => {
    renderAnswer(mode, {
      warnings: [
        'local model reranking unavailable; using local heuristic reranking',
        'Planner unavailable; using the original question.',
      ],
      degradation: { code: 'answer_degraded', detail: 'semantic retrieval unavailable' },
    })
    expect(
      await screen.findByText('Model reranking unavailable. Showing retrieved results.')
    ).toBeTruthy()
    expect(
      screen.getAllByText('Model reranking unavailable. Showing retrieved results.')
    ).toHaveLength(1)
    expect(
      screen.queryByText('local model reranking unavailable; using local heuristic reranking')
    ).toBeNull()
    expect(screen.getByText('Planner unavailable; using the original question.')).toBeTruthy()
    expect(
      screen.getByText(
        mode === 'incomplete'
          ? 'Retrieval incomplete. Evidence may be partial.'
          : 'Semantic search unavailable. Showing exact-term matches.'
      )
    ).toBeTruthy()
  })
}
