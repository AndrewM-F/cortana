import { afterEach, expect, jest, test } from 'bun:test'
import { cleanup, render, screen } from '../../test/render'
import { flush } from 'solid-js'

import type { BrainStatus, DesktopSourceJob, SourceSyncSummary } from '../../types'
import { StatusGlyph } from '../settings/SettingsWorkflowShared'
import { ActivityInbox } from './ActivityInbox'

afterEach(cleanup)

const run = (status: SourceSyncSummary['status'], source: string): SourceSyncSummary => ({
  source,
  project: 'work',
  status,
  started_at: '2026-10-23T00:00:00Z',
  completed_at: '2026-10-23T00:01:00Z',
  documents: 1,
  bytes: 10,
  deleted: 0,
  budget_documents: 0,
  budget_bytes: 0,
  budget_seconds: 0,
})

const chipOf = (element: HTMLElement) => element.closest<HTMLElement>('[data-slot="status-chip"]')

const classesOf = (element: HTMLElement | null) => {
  if (!element) throw new Error('status chip not found')
  return [element, ...element.querySelectorAll('*')].map((node) => node.className).join('|')
}

test('a cancelled sync run reads Cancelled in the neutral tone that Settings uses, not the failed tone', () => {
  render(() => (
    <>
      <ActivityInbox
        status={
          {
            sync_runs: [run('cancelled', 'Cancelled source'), run('failed', 'Failed source')],
          } as unknown as BrainStatus
        }
        sourceJobs={[]}
        onOpenSettings={() => {}}
      />
      <StatusGlyph passed={false} optional />
    </>
  ))
  const cancelled = classesOf(chipOf(screen.getByText('Cancelled')))
  expect(cancelled).toBe(classesOf(screen.getByRole('img', { name: 'Optional' })))
  expect(cancelled).not.toBe(classesOf(chipOf(screen.getByText('Failed'))))
})

test('the elapsed time of running work keeps counting while nothing else changes', () => {
  jest.useFakeTimers()
  try {
    jest.setSystemTime(new Date('2026-10-23T00:00:10Z'))
    const job: DesktopSourceJob = {
      id: 'source-1-1',
      operation: 'trial-sync',
      source: 'work-code',
      kind: 'filesystem',
      project: 'work',
      acl: ['work'],
      status: 'running',
      summary: '',
      log: '',
      started_at_unix_seconds: Date.parse('2026-10-23T00:00:00Z') / 1000,
      completed_at_unix_seconds: null,
      exit_code: null,
      retryable: false,
      writes_indexed_data: true,
      budget: null,
    }
    render(() => (
      <ActivityInbox
        status={
          {
            sync_runs: [
              { ...run('running', 'Running source'), completed_at: null, budget_seconds: 900 },
            ],
          } as unknown as BrainStatus
        }
        sourceJobs={[job]}
        onOpenSettings={() => {}}
      />
    ))
    expect(screen.getByText('10s / 15m')).toBeTruthy()
    expect(screen.getByText('10s / 5m')).toBeTruthy()
    jest.advanceTimersByTime(5000)
    flush()
    expect(screen.getByText('15s / 15m')).toBeTruthy()
    expect(screen.getByText('15s / 5m')).toBeTruthy()
  } finally {
    cleanup()
    jest.useRealTimers()
  }
})
