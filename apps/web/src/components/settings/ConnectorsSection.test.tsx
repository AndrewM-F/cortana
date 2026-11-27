import { afterEach, expect, test } from 'bun:test'
import { cleanup, fireEvent, render, screen, waitFor, within } from '../../test/render'

import { BUILTIN_CONNECTORS } from '../../connectorCatalog'
import type { ConfiguredSourceSummary, SourceSettings } from '../../types'
import { ConnectorsSection } from './ConnectorsSection'

afterEach(cleanup)

function source(name: string, kind: SourceSettings['kind']): SourceSettings {
  return {
    name,
    kind,
    enabled: true,
    project: 'team',
    root: null,
    source: null,
    channels: [],
    repositories: [],
    servers: [],
  } as unknown as SourceSettings
}

const failingSlack: ConfiguredSourceSummary = {
  name: 'chat',
  source: 'chat',
  kind: 'slack',
  project: 'team',
  enabled: true,
  acl: [],
  max_documents: 1,
  max_bytes: 1,
  max_duration_seconds: 1,
  validation: {
    source: 'chat',
    project: 'team',
    kind: 'slack',
    status: 'failed',
    validated_at: '2026-11-27T00:00:00Z',
    documents: null,
    bytes: null,
    max_documents: 1,
    max_bytes: 1,
    max_seconds: 1,
    error: 'missing scope',
  },
}

function renderCatalog(onOpenSources = () => {}) {
  return render(() => (
    <ConnectorsSection
      sources={[source('notes', 'filesystem'), source('chat', 'slack')]}
      sourceSummaries={[failingSlack]}
      sourceJobs={[]}
      onOpenSources={onOpenSources}
    />
  ))
}

const rowNames = () =>
  Array.from(document.querySelectorAll('[data-catalog-entry-id]')).map((row) =>
    row.getAttribute('data-catalog-entry-id')
  )

test('shows every built-in connector with its status', async () => {
  renderCatalog()
  expect(screen.getByText('1 installed · 1 failing · 10 available')).toBeTruthy()
  await waitFor(() => expect(rowNames().length).toBeGreaterThan(0))
  // Groups preview a few rows; open each group so every connector is listed.
  for (const more of screen.queryAllByRole('button', { name: /more$/ })) fireEvent.click(more)
  await waitFor(() =>
    expect(rowNames().toSorted()).toEqual(BUILTIN_CONNECTORS.map((c) => c.kind).toSorted())
  )
  const slack = document.querySelector('[data-catalog-entry-id="slack"]') as HTMLElement
  expect(within(slack).getByText('Failing')).toBeTruthy()
  expect(within(slack).getByText('1 of 1 need attention')).toBeTruthy()
  const files = document.querySelector('[data-catalog-entry-id="filesystem"]') as HTMLElement
  expect(within(files).getByText('Installed')).toBeTruthy()
  const gmail = document.querySelector('[data-catalog-entry-id="gmail"]') as HTMLElement
  expect(within(gmail).getByText('Available')).toBeTruthy()
})

test('status tabs and search narrow the catalog', async () => {
  renderCatalog()
  fireEvent.click(screen.getByRole('tab', { name: 'Failing' }))
  await waitFor(() => expect(rowNames()).toEqual(['slack']))
  fireEvent.click(screen.getByRole('tab', { name: 'Installed' }))
  await waitFor(() => expect(rowNames()).toEqual(['filesystem']))
  fireEvent.click(screen.getByRole('tab', { name: 'All' }))
  fireEvent.input(screen.getByRole('searchbox', { name: 'Search connectors' }), {
    target: { value: 'gitlab' },
  })
  await waitFor(() => expect(rowNames().toSorted()).toEqual(['gitlab', 'gitlab-activity']))
  expect(screen.getByText('2 connectors')).toBeTruthy()
})

test('a connector opens its sources and links to source settings', async () => {
  const opened: string[] = []
  renderCatalog(() => opened.push('sources'))
  fireEvent.click(screen.getByRole('tab', { name: 'Failing' }))
  await waitFor(() => expect(rowNames()).toEqual(['slack']))
  fireEvent.click(document.querySelector('[data-catalog-entry-id="slack"]') as HTMLElement)
  const detail = await waitFor(() => screen.getByRole('region', { name: 'Connector details' }))
  expect(within(detail).getByRole('heading', { name: 'Slack' })).toBeTruthy()
  expect(within(detail).getByText('chat')).toBeTruthy()
  expect(within(detail).getAllByText('Failing').length).toBeGreaterThan(0)
  fireEvent.click(within(detail).getByRole('button', { name: 'Manage' }))
  expect(opened).toEqual(['sources'])
  fireEvent.click(screen.getByRole('button', { name: 'Connectors' }))
  await waitFor(() =>
    expect(screen.queryByRole('region', { name: 'Connector details' })).toBeNull()
  )
})

test('an available connector offers set up', async () => {
  const opened: string[] = []
  renderCatalog(() => opened.push('sources'))
  fireEvent.click(screen.getByRole('tab', { name: 'Available' }))
  fireEvent.input(screen.getByRole('searchbox', { name: 'Search connectors' }), {
    target: { value: 'gmail' },
  })
  await waitFor(() => expect(rowNames()).toEqual(['gmail']))
  fireEvent.click(document.querySelector('[data-catalog-entry-id="gmail"]') as HTMLElement)
  const detail = await waitFor(() => screen.getByRole('region', { name: 'Connector details' }))
  fireEvent.click(within(detail).getByRole('button', { name: 'Set up' }))
  expect(opened).toEqual(['sources'])
})
