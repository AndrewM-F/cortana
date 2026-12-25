import { afterEach, expect, test } from 'bun:test'
import { cleanup, render, screen, within } from '../test/render'
import { demoStatus } from '../demo/demo'
import { UtilityView } from './UtilityView'
import type { BrainStatus } from '../types'

afterEach(cleanup)

test('a source stored under another name than its connector is one row in sync health', () => {
  const configured = demoStatus.ingestion.configured_sources[0]!
  const run = demoStatus.sync_runs[0]!
  const status: BrainStatus = {
    ...demoStatus,
    sources: [{ ...demoStatus.sources[0]!, project: 'work', source: 'work-code' }],
    sync_runs: [{ ...run, project: 'work', source: 'work-code', status: 'succeeded' }],
    ingestion: {
      ...demoStatus.ingestion,
      configured_sources: [
        { ...configured, name: 'code', source: 'work-code', project: 'work', enabled: true },
      ],
    },
  }
  render(() => (
    <UtilityView
      kind="index"
      status={status}
      query=""
      answer={null}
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
  const rows = within(screen.getByRole('table', { name: 'Source sync health' })).getAllByRole('row')
  expect(rows).toHaveLength(1)
  expect(rows[0]!.textContent).toContain('work-code · work')
  expect(rows[0]!.textContent).toContain('succeeded')
})
