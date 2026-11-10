import { afterEach, expect, test } from 'bun:test'
import { cleanup, render, screen } from 'solid-testing-library'
import { Workspace } from './components/Workspace'
import type { AnswerResponse } from './types'

afterEach(cleanup)

// Its own file, so the lazily loaded result views have not been imported yet: the search below
// has already completed when the Workspace renders, before the chunk is ready.
test('a search that finishes before the result views load keeps a busy state, then the answer', async () => {
  const answer: AnswerResponse = {
    query: 'release status',
    answer: 'Releases ship weekly.',
    evidence: [],
    plan: { queries: ['release status'], model_generated: false },
    mode: 'extractive',
    cached: true,
    latency_ms: 1,
    warnings: [],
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
  expect(screen.getByText('Loading results')).toBeTruthy()
  expect(screen.queryByText('Releases ship weekly.')).toBeNull()
  expect(await screen.findByText('Releases ship weekly.')).toBeTruthy()
  expect(screen.queryByText('Loading results')).toBeNull()
})
