import { afterEach, expect, test } from 'bun:test'
import { cleanup, render, screen } from 'solid-testing-library'
import { Workspace } from './components/Workspace'
import type { AnswerResponse } from './types'

afterEach(cleanup)

function renderAnswer(retrievalMode: 'incomplete' | 'lexical-fallback') {
  const answer: AnswerResponse = {
    query: 'release status',
    answer: 'Evidence is limited.',
    evidence: [],
    plan: { queries: ['release status'], model_generated: false },
    mode: 'extractive',
    cached: false,
    latency_ms: 20,
    warnings: [],
    retrieval_mode: retrievalMode,
    retrieval_degraded: true,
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
  expect(
    screen.getByText('Some retrieval did not complete; the evidence may be incomplete.')
  ).toBeTruthy()
  expect(screen.queryByText('lexical fallback')).toBeNull()
})

test('lexical fallback still describes exact-term evidence', async () => {
  renderAnswer('lexical-fallback')
  // The answer view loads on demand, so wait for it.
  expect(await screen.findByText('lexical fallback')).toBeTruthy()
  expect(
    screen.getByText(
      'Embedding retrieval is temporarily unavailable; these citations came from exact-term search.'
    )
  ).toBeTruthy()
  expect(screen.queryByText('incomplete retrieval')).toBeNull()
})
