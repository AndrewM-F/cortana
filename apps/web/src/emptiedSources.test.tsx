import { afterEach, beforeEach, expect, test } from 'bun:test'
import { createSignal, flush } from 'solid-js'

import { demoStatus } from './demo/demo'
import { createEmptiedSourceNotice } from './emptiedSources'
import { cleanup } from './test/render'
import { renderWithToaster, toastCards } from './test/toast'
import type { BrainStatus } from './types'

beforeEach(() => window.localStorage.clear())
afterEach(cleanup)

/** The demo status with the given sources empty since the given times. */
function emptied(since: Record<string, string>, completed = '2026-07-29T14:38:00Z'): BrainStatus {
  const status = structuredClone(demoStatus)
  for (const run of status.sync_runs) {
    run.completed_at = completed
    if (since[run.source]) run.emptied_since = since[run.source]
  }
  return status
}

function open(initial: BrainStatus | null, canRemove = true) {
  const [status, setStatus] = createSignal(initial)
  function Notice() {
    createEmptiedSourceNotice(status, canRemove)
    return null
  }
  renderWithToaster(() => <Notice />)
  flush()
  return (next: BrainStatus | null) => {
    setStatus(() => next)
    flush()
  }
}
const texts = () => toastCards().map((card) => card.textContent)

test('an emptied source is announced once, across polls, scheduled syncs and reloads', () => {
  const update = open(null)
  expect(texts()).toEqual([])
  update(emptied({ 'personal-gmail': 'first' }))
  expect(texts()).toHaveLength(1)
  expect(texts()[0]).toContain(
    'The last sync found nothing in personal-gmail. Its documents were kept. If it really is empty, remove them in Sources.'
  )
  update(emptied({ 'personal-gmail': 'first' }, '2026-07-29T15:38:00Z'))
  expect(texts()).toHaveLength(1)
  cleanup()

  const reloaded = open(emptied({ 'personal-gmail': 'first' }))
  expect(texts()).toEqual([])

  // It recovered and then emptied again: a new occurrence.
  reloaded(emptied({}))
  reloaded(emptied({ 'personal-gmail': 'second' }))
  expect(texts()).toHaveLength(1)
})

test('the notice goes away when the documents come back', () => {
  const update = open(emptied({ 'personal-gmail': 'first' }))
  expect(texts()).toHaveLength(1)
  update(emptied({}))
  expect(toastCards().filter((card) => card.dataset['state'] !== 'closed')).toEqual([])
})

test('several emptied sources share one notice, and the browser points to the desktop app', () => {
  open(emptied({ 'personal-gmail': 'first', 'community-discord': 'first' }), false)
  expect(texts()).toHaveLength(1)
  expect(texts()[0]).toContain(
    'The last sync found nothing in personal-gmail, community-discord. Their documents were kept. If they really are empty, remove them in Cortana Desktop.'
  )
})
