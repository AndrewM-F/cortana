import { act } from './test/act'
import { searchField } from './test/searchMenu'
import { expect, test } from 'bun:test'
import { fireEvent, screen, waitFor, within } from './test/render'
import { parseBrainGraphPage } from './api/graphResponse'
import { answerResponse } from './test/fixtures'
import type { BrainGraphPage } from './types'
import {
  deferred,
  graphNode,
  graphPageWithEnabledEdgeKinds,
  railButton,
  renderApp,
  selectHeaderAction,
  state,
} from './test/utilityAppHarness'

test('Graph is a separate full-screen sidebar view and Timeline remains result-only', async () => {
  await renderApp()

  // Graph routes to a full-screen workspace view without a duplicate top tab.
  fireEvent.click(railButton('Graph'))
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        name: 'Graph unavailable',
      })
    ).toBeTruthy()
  )
  // Not the page's only alert: the screen-reader announcer has the role too, once used.
  expect(
    screen.getByRole('heading', { name: 'Graph unavailable' }).closest('[role="alert"]')
  ).toBeTruthy()
  expect(
    screen.queryByRole('tab', {
      name: 'Graph',
    })
  ).toBeNull()
  expect(railButton('Graph').hasAttribute('data-active')).toBe(true)
  expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()

  // Without a search result the Timeline rail stays disabled and cannot
  // select the result-only timeline tab.
  expect(
    screen.queryByRole('tab', {
      name: 'Timeline',
    })
  ).toBeNull()

  // A search result unlocks Timeline, which routes to the workspace Timeline
  // tab and unselects Graph.
  state.answer = () => Promise.resolve(answerResponse)
  const input = searchField()
  fireEvent.input(input, {
    target: {
      value: 'release cadence',
    },
  })
  fireEvent.submit(input.closest('form')!)
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'release cadence',
      })
    ).toBeTruthy()
  )
  fireEvent.click(
    screen.getByRole('tab', {
      name: 'Timeline',
    })
  )
  await waitFor(() =>
    expect(
      screen
        .getByRole('tab', {
          name: 'Timeline',
        })
        .getAttribute('aria-selected')
    ).toBe('true')
  )
  expect(railButton('Graph').hasAttribute('data-active')).toBe(false)
  expect(
    screen.queryByRole('tab', {
      name: 'Graph',
    })
  ).toBeNull()

  // Knowledge returns the workspace to its default tab.
  fireEvent.click(railButton('Knowledge'))
  await waitFor(() =>
    expect(
      screen
        .getByRole('tab', {
          name: 'Document',
        })
        .getAttribute('aria-selected')
    ).toBe('true')
  )
  expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
})
// Full-screen graph hides the side panels (they stay mounted to keep their state).
function visibleSourcePanel() {
  const panel = document.querySelector('[data-m7-source-panel]')
  return panel && !panel.closest('[hidden]') ? panel : null
}
test('Graph expands to full width and hides the source and context panels', async () => {
  await renderApp()

  // The tablet document layout keeps sources inline and context in its Sheet.
  expect(visibleSourcePanel()).toBeTruthy()
  expect(screen.queryByText('Agent context')?.textContent ?? null).toBeNull()
  fireEvent.click(railButton('Graph'))
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        name: 'Graph unavailable',
      })
    ).toBeTruthy()
  )

  // Full-screen graph: no source panel, no context panel, no workspace tabs,
  // and the shell marks the layout so the graph spans the full width.
  expect(visibleSourcePanel()).toBeNull()
  expect(screen.queryByText('Agent context')?.textContent ?? null).toBeNull()
  expect(
    screen.queryByRole('tab', {
      name: 'Graph',
    })
  ).toBeNull()
  expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()

  // The title-bar source action leaves the full-screen graph so the panel
  // becomes reachable again instead of silently doing nothing.
  await selectHeaderAction('Open sources')
  await waitFor(() => expect(visibleSourcePanel()).toBeTruthy())
  expect(
    screen
      .getByRole('tab', {
        name: 'Document',
      })
      .getAttribute('aria-selected')
  ).toBe('true')

  // Re-entering the graph hides the panels again; Knowledge restores them.
  fireEvent.click(railButton('Graph'))
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        name: 'Graph unavailable',
      })
    ).toBeTruthy()
  )
  expect(visibleSourcePanel()).toBeNull()
  fireEvent.click(railButton('Knowledge'))
  await waitFor(() => expect(visibleSourcePanel()).toBeTruthy())
  expect(screen.queryByText('Agent context')?.textContent ?? null).toBeNull()
})
test('graph and timeline evidence actions open the selected source', async () => {
  state.answer = () => Promise.resolve(answerResponse)
  await renderApp()
  const input = searchField()
  fireEvent.input(input, {
    target: {
      value: 'release cadence',
    },
  })
  fireEvent.submit(input.closest('form')!)
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'release cadence',
      })
    ).toBeTruthy()
  )
  for (const surface of ['Graph', 'Timeline']) {
    if (surface === 'Graph') {
      fireEvent.click(railButton('Graph'))
      await waitFor(() =>
        expect(
          screen.getByRole('button', {
            name: 'Open evidence: Deployment playbook',
          })
        ).toBeTruthy()
      )
      expect(
        screen.queryByRole('tab', {
          name: 'Graph',
        })
      ).toBeNull()
    } else {
      fireEvent.click(
        screen.getByRole('tab', {
          name: 'Timeline',
        })
      )
      await waitFor(() =>
        expect(
          screen
            .getByRole('tab', {
              name: surface,
            })
            .getAttribute('aria-selected')
        ).toBe('true')
      )
    }
    // The view's code can still be loading when its tab is selected.
    const evidenceButton = await screen.findByRole('button', {
      name:
        surface === 'Graph'
          ? 'Open evidence: Deployment playbook'
          : new RegExp(`${surface} evidence: Deployment playbook`),
    })
    fireEvent.click(evidenceButton)
    await waitFor(() =>
      expect(
        screen
          .getByRole('tab', {
            name: /Evidence/,
          })
          .getAttribute('aria-selected')
      ).toBe('true')
    )
    expect(
      await screen.findByRole('heading', {
        level: 1,
        name: 'Deployment playbook',
      })
    ).toBeTruthy()
  }
  expect(
    screen
      .getByRole('link', {
        name: 'Retrieved passage',
      })
      .getAttribute('href')
  ).toBe('#passage')
  expect(
    screen
      .getByRole('link', {
        name: 'Related evidence',
      })
      .getAttribute('href')
  ).toBe('#related')
  expect(document.getElementById('passage')).toBeTruthy()
  expect(document.getElementById('related')).toBeTruthy()
})
test('graph view renders indexed document nodes when the graph endpoint responds', async () => {
  state.graph = {
    nodes: [
      {
        id: 'document:release-process',
        kind: 'document',
        label: 'Release process',
        project: 'work',
        source: 'work-code',
        document_id: 'release-process-id',
      },
    ],
    edges: [],
    next_cursor: null,
  }
  try {
    await renderApp()
    fireEvent.click(railButton('Graph'))
    await waitFor(() => expect(screen.getByText('Showing 1 of 1 document · 0 links')).toBeTruthy())
    const node = screen.getByRole('button', {
      name: 'Open document: Release process',
    })
    node.focus()
    fireEvent.keyDown(node, {
      key: 'Enter',
    })
    // Re-query at click time so a slow-runner re-render cannot leave the
    // click targeting a detached button.
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Open document: Release process',
      })
    )
    const selection = await waitFor(
      () =>
        screen.getByRole('complementary', {
          name: 'Selected graph node',
        }),
      {
        timeout: 15_000,
      }
    )
    expect(selection.getAttribute('aria-live')).toBe('polite')
    expect(
      within(selection).getByRole('button', {
        name: 'Open document',
      })
    ).toBeTruthy()
  } finally {
    state.graph = null
  }
})
test('graph relationship filter falls back to all when fresh metadata disables it', async () => {
  const refreshedAllGraph = deferred<BrainGraphPage>()
  let allRequests = 0
  state.getGraph = (request) => {
    if (request.options?.edgeKind === 'references') {
      return Promise.resolve(graphPageWithEnabledEdgeKinds(['mentions'], 'Filtered document'))
    }
    allRequests += 1
    if (allRequests === 1) {
      return Promise.resolve(
        graphPageWithEnabledEdgeKinds(['references', 'mentions'], 'Initial document')
      )
    }
    return refreshedAllGraph.promise
  }

  await renderApp()
  fireEvent.click(railButton('Graph'))
  const select = (await screen.findByRole('combobox', {
    name: 'Filter graph relationships',
  })) as HTMLSelectElement
  await waitFor(() => expect(select.querySelector('option[value="references"]')).not.toBeNull())

  fireEvent.change(select, { target: { value: 'references' } })
  await waitFor(() => expect(state.graphCalls).toHaveLength(3))
  await screen.findByText('Loading knowledge graph')
  expect(screen.queryByRole('button', { name: 'Open document: Initial document' })).toBeNull()

  await act(async () => {
    refreshedAllGraph.resolve(graphPageWithEnabledEdgeKinds(['mentions'], 'Refreshed document'))
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
  await screen.findByRole('button', { name: 'Open document: Refreshed document' })
  const refreshedSelect = screen.getByRole('combobox', {
    name: 'Filter graph relationships',
  }) as HTMLSelectElement

  expect(state.graphCalls.map((request) => request.options?.edgeKind)).toEqual([
    undefined,
    'references',
    undefined,
  ])
  expect(refreshedSelect.value).toBe('all')
  expect(refreshedSelect.querySelector('option[value="references"]')).toBeNull()
  expect(state.graphCalls).toHaveLength(3)
})
test('graph relationship filter treats an empty enabled list as authoritative', async () => {
  let allRequests = 0
  state.getGraph = (request) => {
    if (request.options?.edgeKind === 'references') {
      return Promise.resolve(graphPageWithEnabledEdgeKinds([], 'Filtered empty graph'))
    }
    allRequests += 1
    return Promise.resolve(
      graphPageWithEnabledEdgeKinds(
        allRequests === 1 ? ['references'] : [],
        allRequests === 1 ? 'Initial empty graph' : 'All empty graph'
      )
    )
  }

  await renderApp()
  fireEvent.click(railButton('Graph'))
  const select = (await screen.findByRole('combobox', {
    name: 'Filter graph relationships',
  })) as HTMLSelectElement
  await waitFor(() => expect(select.querySelector('option[value="references"]')).not.toBeNull())

  fireEvent.change(select, { target: { value: 'references' } })
  await waitFor(() => expect(state.graphCalls).toHaveLength(3))
  await screen.findByRole('button', { name: 'Open document: All empty graph' })
  const refreshedSelect = screen.getByRole('combobox', {
    name: 'Filter graph relationships',
  }) as HTMLSelectElement
  expect(refreshedSelect.value).toBe('all')
  expect(refreshedSelect.querySelectorAll('option')).toHaveLength(1)
  expect(state.graphCalls.map((request) => request.options?.edgeKind)).toEqual([
    undefined,
    'references',
    undefined,
  ])
})
test('graph relationship filter stays selected when response metadata is legacy', async () => {
  state.getGraph = (request) =>
    Promise.resolve(
      request.options?.edgeKind === 'references'
        ? graphPageWithEnabledEdgeKinds(undefined, 'Legacy response')
        : graphPageWithEnabledEdgeKinds(['references'])
    )

  await renderApp()
  fireEvent.click(railButton('Graph'))
  const select = (await screen.findByRole('combobox', {
    name: 'Filter graph relationships',
  })) as HTMLSelectElement
  await waitFor(() => expect(select.querySelector('option[value="references"]')).not.toBeNull())
  fireEvent.change(select, { target: { value: 'references' } })
  await screen.findByRole('button', { name: 'Open document: Legacy response' })

  const refreshedSelect = screen.getByRole('combobox', {
    name: 'Filter graph relationships',
  }) as HTMLSelectElement
  expect(refreshedSelect.value).toBe('references')
  expect(state.graphCalls.map((request) => request.options?.edgeKind)).toEqual([
    undefined,
    'references',
  ])
})
test('malformed graph metadata is rejected without a filter fallback request', async () => {
  const malformedResponse = {
    ...graphPageWithEnabledEdgeKinds(undefined, 'Malformed response'),
    derivation: {
      enabled_edge_kinds: ['unknown'],
    },
  }
  state.getGraph = (request) =>
    request.options?.edgeKind === 'references'
      ? Promise.resolve(parseBrainGraphPage(malformedResponse))
      : Promise.resolve(graphPageWithEnabledEdgeKinds(['references']))

  await renderApp()
  fireEvent.click(railButton('Graph'))
  const select = (await screen.findByRole('combobox', {
    name: 'Filter graph relationships',
  })) as HTMLSelectElement
  await waitFor(() => expect(select.querySelector('option[value="references"]')).not.toBeNull())
  fireEvent.change(select, { target: { value: 'references' } })
  await screen.findByText('Graph response was malformed')

  expect(state.graphCalls.map((request) => request.options?.edgeKind)).toEqual([
    undefined,
    'references',
  ])
})
test('a late graph response cannot clear a newer enabled relationship filter', async () => {
  const staleDisabledFilterResponse = deferred<BrainGraphPage>()
  state.getGraph = (request) => {
    if (request.options?.edgeKind === 'references') return staleDisabledFilterResponse.promise
    if (request.options?.edgeKind === 'mentions') {
      return Promise.resolve(graphPageWithEnabledEdgeKinds(['mentions'], 'Mentions document'))
    }
    return Promise.resolve(graphPageWithEnabledEdgeKinds(['references', 'mentions']))
  }

  await renderApp()
  fireEvent.click(railButton('Graph'))
  const select = (await screen.findByRole('combobox', {
    name: 'Filter graph relationships',
  })) as HTMLSelectElement
  await waitFor(() => expect(select.querySelector('option[value="mentions"]')).not.toBeNull())

  fireEvent.change(select, { target: { value: 'references' } })
  await waitFor(() => expect(state.graphCalls).toHaveLength(2))
  fireEvent.change(select, { target: { value: 'mentions' } })
  await screen.findByRole('button', { name: 'Open document: Mentions document' })
  expect(select.value).toBe('mentions')
  expect(state.graphCalls).toHaveLength(3)

  await act(async () => {
    staleDisabledFilterResponse.resolve(graphPageWithEnabledEdgeKinds(['mentions']))
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
  expect(select.value).toBe('mentions')
  expect(state.graphCalls).toHaveLength(3)
})
test('graph pagination keeps provenance from repeated source relationships', async () => {
  const workspaceId = 'workspace:personal'
  const sourceId = 'source:%5B%22personal%22%2C%22notes%22%5D'
  const supportEdge = (recordId: string): BrainGraphPage['edges'][number] => ({
    source: workspaceId,
    target: sourceId,
    kind: 'contains',
    contract_version: 'cortana.knowledge-graph.v1',
    origin: 'explicit',
    derivation_version: 'cortana.graph-derivation.v1',
    confidence: null,
    citation_authority: true,
    updated_at: '2026-11-08T12:00:00Z',
    project: 'personal',
    acl: [],
    support: {
      record_ids: [recordId],
      invalidation_keys: [`document:${recordId}@sha256:${recordId}-revision`],
    },
  })
  const firstPage: BrainGraphPage = {
    nodes: [
      graphNode('personal', workspaceId, 'workspace', 'personal', null, null),
      graphNode('personal', sourceId, 'source', 'notes', 'notes', null),
      graphNode(
        'personal',
        'document:record-newer',
        'document',
        'Newer note',
        'notes',
        'record-newer'
      ),
    ],
    edges: [
      supportEdge('record-newer'),
      {
        ...supportEdge('record-newer'),
        source: sourceId,
        target: 'document:record-newer',
      },
    ],
    next_cursor: 'next-page',
  }
  const nextPage: BrainGraphPage = {
    nodes: [
      graphNode('personal', workspaceId, 'workspace', 'personal', null, null),
      graphNode('personal', sourceId, 'source', 'notes', 'notes', null),
      graphNode(
        'personal',
        'document:record-older',
        'document',
        'Older note',
        'notes',
        'record-older'
      ),
    ],
    edges: [
      supportEdge('record-older'),
      {
        ...supportEdge('record-older'),
        source: sourceId,
        target: 'document:record-older',
      },
    ],
    next_cursor: null,
  }
  state.getGraph = (request) => Promise.resolve(request.cursor ? nextPage : firstPage)

  await renderApp()
  fireEvent.click(railButton('Graph'))
  await screen.findByRole('button', { name: 'Load more nodes' })
  await waitFor(() =>
    expect(
      (screen.getByRole('button', { name: 'Load more nodes' }) as HTMLButtonElement).disabled
    ).toBe(false)
  )
  fireEvent.click(screen.getByRole('button', { name: 'Load more nodes' }))
  await waitFor(() =>
    expect(state.graphCalls.some((request) => request.cursor === 'next-page')).toBe(true)
  )
  await waitFor(() => expect(screen.getByText('Showing 4 of 4 nodes · 3 links')).toBeTruthy())

  fireEvent.click(screen.getByRole('button', { name: 'Focus workspace: personal' }))
  await waitFor(() =>
    expect(
      screen.getByText('Explicit relationship · 2 supporting records · citation-capable')
    ).toBeTruthy()
  )
})
test('focusing a graph node omits the document query and overview restores it', async () => {
  const overviewPage: BrainGraphPage = {
    nodes: [
      {
        id: 'document:release-process',
        kind: 'document',
        label: 'Release process in overview',
        project: 'work',
        source: 'work-code',
        document_id: 'release-process-id',
      },
    ],
    edges: [],
    next_cursor: null,
  }
  const focusedPage: BrainGraphPage = {
    nodes: [
      {
        id: 'document:release-process',
        kind: 'document',
        label: 'Release process focused',
        project: 'work',
        source: 'work-code',
        document_id: 'release-process-id',
      },
    ],
    edges: [],
    next_cursor: null,
  }
  state.getGraph = (request) =>
    Promise.resolve(request.options?.focusDocumentId ? focusedPage : overviewPage)

  try {
    await renderApp()
    const documentFilter = screen.getByRole('textbox', { name: 'Filter documents' })
    fireEvent.input(documentFilter, { target: { value: 'release notes' } })
    await new Promise((resolve) => setTimeout(resolve, 300))

    fireEvent.click(railButton('Graph'))
    await screen.findByRole('button', { name: 'Open document: Release process in overview' })
    expect(state.graphCalls.at(-1)?.query).toBe('release notes')
    expect(state.graphCalls.at(-1)?.options?.focusDocumentId).toBeUndefined()

    fireEvent.click(
      screen.getByRole('button', { name: 'Open document: Release process in overview' })
    )
    fireEvent.click(await screen.findByRole('button', { name: 'Expand one-hop relationships' }))
    await screen.findByRole('button', { name: 'Open document: Release process focused' })
    await waitFor(() => {
      const request = state.graphCalls.at(-1)
      expect(request?.options?.focusDocumentId).toBe('release-process-id')
      expect(request?.query).toBeUndefined()
      expect(request?.cursor).toBeUndefined()
    })
    fireEvent.click(screen.getByRole('button', { name: 'Return to graph overview' }))
    await screen.findByRole('button', { name: 'Open document: Release process in overview' })
    await waitFor(() => {
      const request = state.graphCalls.at(-1)
      expect(request?.options?.focusDocumentId).toBeUndefined()
      expect(request?.query).toBe('release notes')
    })

    fireEvent.click(railButton('Knowledge'))
    expect(
      (screen.getByRole('textbox', { name: 'Filter documents' }) as HTMLInputElement).value
    ).toBe('release notes')
  } finally {
    state.getGraph = null
  }
})
test('large graph pages render through a bounded keyboard-operable window', async () => {
  state.graph = {
    nodes: Array.from(
      {
        length: 30,
      },
      (_, index) => ({
        id: `document:${index}`,
        kind: 'document' as const,
        label: `Document ${index}`,
        project: 'work',
        source: 'work-code',
        document_id: `document-${index}`,
      })
    ),
    edges: [],
    next_cursor: null,
  }
  try {
    await renderApp()
    fireEvent.click(railButton('Graph'))
    await waitFor(
      () => expect(screen.getByText('Showing 12 of 30 documents · 0 links')).toBeTruthy(),
      {
        timeout: 15_000,
      }
    )
    expect(
      screen.getAllByRole('button', {
        name: /^Open document: Document/,
      })
    ).toHaveLength(12)
    const showMore = screen.getByRole('button', {
      name: 'Show more nodes',
    })
    showMore.focus()
    // Re-query at click time so a slow-runner re-render cannot leave the
    // click targeting a detached button.
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Show more nodes',
      })
    )
    await waitFor(
      () => expect(screen.getByText('Showing 24 of 30 documents · 0 links')).toBeTruthy(),
      {
        timeout: 15_000,
      }
    )
    expect(
      screen.getAllByRole('button', {
        name: /^Open document: Document/,
      })
    ).toHaveLength(24)
  } finally {
    state.graph = null
  }
})
test('graph pagination keeps the active filter scope and restores its cached page', async () => {
  // oxlint-disable-next-line unicorn/consistent-function-scoping -- test-local graph fixture
  const node = (id: string, label: string) => ({
    id: `document:${id}`,
    kind: 'document' as const,
    label,
    project: 'personal',
    source: 'personal-notes',
    document_id: id,
  })
  const page = (records: Array<[string, string]>, cursor: string | null): BrainGraphPage => {
    const nodes = records.map(([id, label]) => node(id, label))
    return {
      nodes,
      edges: nodes.slice(1).map((entry) => ({
        source: 'document:focus-doc',
        target: entry.id,
        kind: 'references' as const,
        origin: 'inferred' as const,
        confidence: 0.9,
      })),
      next_cursor: cursor,
    }
  }
  const firstPage = page(
    [
      ['focus-doc', 'Focused document'],
      ['first-doc', 'First page document'],
    ],
    'scoped-page-2'
  )
  const secondPage = page([['next-doc', 'Next page document']], 'scoped-page-3')
  const thirdPage = page([['third-doc', 'Third page document']], null)
  const refreshedFirstPage = page([['focus-doc', 'Focused document (updated)']], 'fresh-page-2')
  const refreshedSecondPage = page([['next-doc', 'Next page document (updated)']], 'fresh-page-3')
  const refreshedThirdPage = page([['third-doc', 'Third page document (updated)']], 'fresh-page-4')
  const refreshedFourthPage = page([['fourth-doc', 'Fourth page document']], null)
  const retryFirstPage = page([['focus-doc', 'Focused document (retry)']], 'retry-page-2')
  const retrySecondPage = page([['next-doc', 'Next page document (retry)']], 'retry-page-3')
  const mentionsPage = page([['mentions-doc', 'Mentions scope document']], null)
  const lateRevalidation = deferred<BrainGraphPage>()
  const staleScopeRevalidation = deferred<BrainGraphPage>()
  const staleRefreshPage = page([['stale-doc', 'Stale revalidation document']], 'stale-page-2')
  let refreshMode:
    | 'normal'
    | 'revalidation-hold'
    | 'append-expired'
    | 'retry'
    | 'fresh'
    | 'scope-change' = 'normal'
  let revalidationSignal: AbortSignal | undefined
  let staleScopeSignal: AbortSignal | undefined
  state.getGraph = (request, signal) => {
    if (request.options?.edgeKind === 'mentions') return Promise.resolve(mentionsPage)
    if (refreshMode === 'revalidation-hold' && request.options?.edgeKind === 'references') {
      if (!request.cursor) {
        revalidationSignal = signal
        return lateRevalidation.promise
      }
      if (request.cursor === 'fresh-page-2') return Promise.resolve(refreshedSecondPage)
    }
    if (
      refreshMode === 'append-expired' &&
      request.options?.edgeKind === 'references' &&
      request.cursor === 'fresh-page-3'
    ) {
      return Promise.reject(new Error('Graph data failed (409)'))
    }
    if (refreshMode === 'retry' && request.options?.edgeKind === 'references') {
      if (!request.cursor) return Promise.resolve(retryFirstPage)
      if (request.cursor === 'retry-page-2') return Promise.resolve(retrySecondPage)
      if (request.cursor === 'retry-page-3') return Promise.resolve(thirdPage)
    }
    if (refreshMode === 'scope-change' && request.options?.edgeKind === 'references') {
      if (!request.cursor) {
        staleScopeSignal = signal
        return staleScopeRevalidation.promise
      }
    }
    if (refreshMode === 'fresh' && request.options?.edgeKind === 'references') {
      if (!request.cursor) return Promise.resolve(refreshedFirstPage)
      if (request.cursor === 'fresh-page-2') return Promise.resolve(refreshedSecondPage)
      if (request.cursor === 'fresh-page-3') return Promise.resolve(refreshedThirdPage)
      if (request.cursor === 'fresh-page-4') return Promise.resolve(refreshedFourthPage)
    }
    if (request.cursor === 'scoped-page-2') return Promise.resolve(secondPage)
    if (request.cursor === 'scoped-page-3') return Promise.resolve(thirdPage)
    return Promise.resolve(firstPage)
  }

  try {
    await renderApp()
    fireEvent.click(railButton('Graph'))
    await screen.findByRole('button', { name: 'Open document: Focused document' })

    fireEvent.change(screen.getByRole('combobox', { name: 'Filter graph relationships' }), {
      target: { value: 'references' },
    })
    await waitFor(() => expect(state.graphCalls.at(-1)?.options?.edgeKind).toBe('references'))
    fireEvent.change(
      await screen.findByRole('combobox', { name: 'Filter graph relationship origin' }),
      {
        target: { value: 'inferred' },
      }
    )
    await waitFor(() => expect(state.graphCalls.at(-1)?.options?.origin).toBe('inferred'))
    fireEvent.change(
      await screen.findByRole('combobox', { name: 'Filter graph minimum confidence' }),
      {
        target: { value: '0.75' },
      }
    )
    await waitFor(() => expect(state.graphCalls.at(-1)?.options?.minConfidence).toBe(0.75))

    const scopedRequest = state.graphCalls.at(-1)!
    expect(scopedRequest.options).toMatchObject({
      edgeKind: 'references',
      origin: 'inferred',
      minConfidence: 0.75,
    })
    await screen.findByText(/Showing 2 of 2 documents/)
    const requestCount = state.graphCalls.length
    await waitFor(() =>
      expect(
        (screen.getByRole('button', { name: 'Load more nodes' }) as HTMLButtonElement).disabled
      ).toBe(false)
    )
    fireEvent.click(screen.getByRole('button', { name: 'Load more nodes' }))
    await waitFor(() => expect(state.graphCalls).toHaveLength(requestCount + 1))
    expect(state.graphCalls.at(-1)).toEqual({
      project: scopedRequest.project,
      source: scopedRequest.source,
      query: scopedRequest.query,
      cursor: 'scoped-page-2',
      options: scopedRequest.options,
    })
    await screen.findByRole('button', { name: 'Open document: Next page document' })

    // Cached pages stay visible during revalidation, but their revision-bound
    // cursor cannot be used until the fresh cursor chain has been rebuilt.
    refreshMode = 'revalidation-hold'
    fireEvent.click(railButton('Knowledge'))
    await waitFor(() =>
      expect(screen.queryByRole('button', { name: 'Load more nodes' })).toBeNull()
    )
    fireEvent.click(railButton('Graph'))
    await waitFor(() => {
      const request = state.graphCalls.at(-1)
      expect(request?.cursor).toBeUndefined()
      expect(request?.options).toMatchObject(scopedRequest.options!)
    })
    await screen.findByRole('button', { name: 'Open document: Next page document' })
    expect(revalidationSignal).toBeDefined()
    expect(revalidationSignal?.aborted).toBe(false)
    const beforeStaleAppend = state.graphCalls.length
    const disabledLoadMore = screen.getByRole('button', { name: 'Refresh graph to continue' })
    expect(disabledLoadMore.getAttribute('aria-disabled')).toBe('true')
    fireEvent.click(disabledLoadMore)
    expect(state.graphCalls).toHaveLength(beforeStaleAppend)
    lateRevalidation.resolve(refreshedFirstPage)
    await screen.findByRole('button', { name: 'Open document: Next page document (updated)' })
    await waitFor(() =>
      expect(
        (screen.getByRole('button', { name: 'Load more nodes' }) as HTMLButtonElement).disabled
      ).toBe(false)
    )
    expect(state.graphCalls.slice(beforeStaleAppend).map((request) => request.cursor)).toEqual([
      'fresh-page-2',
    ])

    // A cursor can expire after a successful refresh. Surface the 409, prevent
    // reuse, and let Retry graph fetch the full loaded window with fresh cursors.
    refreshMode = 'append-expired'
    const expiredAppendStart = state.graphCalls.length
    fireEvent.click(screen.getByRole('button', { name: 'Load more nodes' }))
    await screen.findByText(/Graph data failed \(409\)/)
    expect(state.graphCalls.slice(expiredAppendStart).map((request) => request.cursor)).toEqual([
      'fresh-page-3',
    ])
    expect(screen.getByRole('button', { name: 'Retry graph' })).toBeTruthy()
    const blockedAfterExpiry = screen.getByRole('button', {
      name: 'Refresh graph to continue',
    })
    expect(blockedAfterExpiry.getAttribute('aria-disabled')).toBe('true')
    fireEvent.click(blockedAfterExpiry)
    expect(state.graphCalls).toHaveLength(expiredAppendStart + 1)

    refreshMode = 'retry'
    const retryRequestStart = state.graphCalls.length
    fireEvent.click(screen.getByRole('button', { name: 'Retry graph' }))
    await screen.findByRole('button', { name: 'Open document: Next page document (retry)' })
    await waitFor(() =>
      expect(
        (screen.getByRole('button', { name: 'Load more nodes' }) as HTMLButtonElement).disabled
      ).toBe(false)
    )
    expect(state.graphCalls.slice(retryRequestStart).map((request) => request.cursor)).toEqual([
      undefined,
      'retry-page-2',
    ])
    const retryAppendStart = state.graphCalls.length
    fireEvent.click(screen.getByRole('button', { name: 'Load more nodes' }))
    await screen.findByRole('button', { name: 'Open document: Third page document' })
    expect(state.graphCalls.slice(retryAppendStart).map((request) => request.cursor)).toEqual([
      'retry-page-3',
    ])

    // A refresh completed before a later append revalidates only the cached
    // three-page window, updates those pages, and uses the refreshed cursor.
    refreshMode = 'fresh'
    const freshRequestStart = state.graphCalls.length
    fireEvent.click(railButton('Knowledge'))
    await waitFor(() =>
      expect(
        screen.queryByRole('button', { name: 'Open document: Third page document' })
      ).toBeNull()
    )
    fireEvent.click(railButton('Graph'))
    await screen.findByRole('button', { name: 'Open document: Third page document (updated)' })
    expect(state.graphCalls.slice(freshRequestStart).map((request) => request.cursor)).toEqual([
      undefined,
      'fresh-page-2',
      'fresh-page-3',
    ])
    expect(
      state.graphCalls
        .slice(freshRequestStart)
        .every(
          (request) => JSON.stringify(request.options) === JSON.stringify(scopedRequest.options)
        )
    ).toBe(true)
    expect(screen.queryByRole('button', { name: 'Open document: First page document' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Open document: Next page document' })).toBeNull()
    const freshAppendStart = state.graphCalls.length
    fireEvent.click(screen.getByRole('button', { name: 'Load more nodes' }))
    await waitFor(() => expect(state.graphCalls).toHaveLength(freshAppendStart + 1))
    expect(state.graphCalls.at(-1)).toMatchObject({
      cursor: 'fresh-page-4',
      options: scopedRequest.options,
    })
    await screen.findByRole('button', { name: 'Open document: Fourth page document' })

    // A scope change aborts an in-flight multi-page revalidation and its late
    // response cannot overwrite the new filter's graph.
    refreshMode = 'scope-change'
    fireEvent.click(railButton('Knowledge'))
    await waitFor(() =>
      expect(
        screen.queryByRole('button', { name: 'Open document: Fourth page document' })
      ).toBeNull()
    )
    fireEvent.click(railButton('Graph'))
    await waitFor(() => {
      const request = state.graphCalls.at(-1)
      expect(request?.cursor).toBeUndefined()
      expect(request?.options).toMatchObject(scopedRequest.options!)
    })
    fireEvent.change(screen.getByRole('combobox', { name: 'Filter graph relationships' }), {
      target: { value: 'mentions' },
    })
    await screen.findByRole('button', { name: 'Open document: Mentions scope document' })
    expect(staleScopeSignal?.aborted).toBe(true)
    const afterScopeChange = state.graphCalls.length
    staleScopeRevalidation.resolve(staleRefreshPage)
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(state.graphCalls).toHaveLength(afterScopeChange)
    expect(
      screen.queryByRole('button', { name: 'Open document: Stale revalidation document' })
    ).toBeNull()
    fireEvent.click(railButton('Knowledge'))
  } finally {
    lateRevalidation.resolve(staleRefreshPage)
    staleScopeRevalidation.resolve(staleRefreshPage)
    state.getGraph = null
  }
})
test('closing and reopening graph aborts and discards a stale expansion response', async () => {
  const stale = deferred<BrainGraphPage>()
  const fresh = deferred<BrainGraphPage>()
  let staleSignal: AbortSignal | undefined
  state.getGraph = (_project, signal) => {
    if (staleSignal) return fresh.promise
    staleSignal = signal
    return stale.promise
  }
  // oxlint-disable-next-line unicorn/consistent-function-scoping -- test-local page fixture
  const page = (label: string): BrainGraphPage => ({
    nodes: [
      {
        id: `document:${label}`,
        kind: 'document',
        label,
        project: 'work',
        source: 'work-code',
        document_id: `${label}-id`,
      },
    ],
    edges: [],
    next_cursor: null,
  })
  try {
    await renderApp()
    fireEvent.click(railButton('Graph'))
    const loading = await screen.findByRole('heading', {
      name: 'Loading knowledge graph',
    })
    expect(loading.closest('[role="status"]')).toBeTruthy()
    fireEvent.click(railButton('Knowledge'))
    await waitFor(() => expect(staleSignal?.aborted).toBe(true))
    fireEvent.click(railButton('Graph'))
    fresh.resolve(page('Fresh graph node'))
    await waitFor(() =>
      expect(
        screen.getByRole('button', {
          name: 'Open document: Fresh graph node',
        })
      ).toBeTruthy()
    )
    stale.resolve(page('Stale graph node'))
    await waitFor(() =>
      expect(
        screen.queryByRole('button', {
          name: 'Open document: Stale graph node',
        })
      ).toBeNull()
    )
  } finally {
    state.getGraph = null
  }
})
test('timeline order controls navigate to the selected evidence entry', async () => {
  state.answer = () =>
    Promise.resolve({
      ...answerResponse,
      evidence: [
        {
          chunk_id: 'old-notes',
          source: 'personal-notes',
          source_id: 'notes-old',
          title: 'Old notes',
          uri: null,
          content: 'Old evidence excerpt',
          score: 0.55,
          semantic_rank: 4,
          lexical_rank: null,
          updated_at: '2025-01-01T00:00:00Z',
        },
        {
          chunk_id: 'new-notes',
          source: 'personal-notes',
          source_id: 'notes-new',
          title: 'Newest notes',
          uri: null,
          content: 'New evidence excerpt',
          score: 0.92,
          semantic_rank: 1,
          lexical_rank: null,
          updated_at: '2026-01-01T00:00:00Z',
        },
      ],
      query: 'timeline sort',
      answer: 'Sorted evidence appears in a date timeline.',
      plan: {
        ...answerResponse.plan,
        queries: ['timeline sort'],
      },
    })
  await renderApp()
  const input = searchField()
  fireEvent.input(input, {
    target: {
      value: 'timeline sort',
    },
  })
  fireEvent.submit(input.closest('form')!)
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'timeline sort',
      })
    ).toBeTruthy()
  )
  fireEvent.click(
    screen.getByRole('tab', {
      name: 'Timeline',
    })
  )
  await waitFor(() =>
    expect(
      screen
        .getByRole('tab', {
          name: 'Timeline',
        })
        .getAttribute('aria-selected')
    ).toBe('true')
  )
  fireEvent.click(
    await screen.findByRole('button', {
      name: 'Timeline evidence: Old notes',
    })
  )
  await waitFor(() =>
    expect(
      screen
        .getByRole('tab', {
          name: /Evidence/,
        })
        .getAttribute('aria-selected')
    ).toBe('true')
  )
  expect(
    await screen.findByRole('heading', {
      level: 1,
      name: 'Old notes',
    })
  ).toBeTruthy()
})

const focusWorkCodeSource = async () => {
  fireEvent.click(railButton('Graph'))
  fireEvent.click(await screen.findByRole('button', { name: 'Focus source: work-code' }))
  await screen.findByText('Choose a document')
}
test('focusing the source already in scope from the graph reloads its document list', async () => {
  let listReads = 0
  state.getDocuments = () => {
    listReads += 1
    return Promise.reject(new Error('Document list failed (502)'))
  }
  state.graph = {
    nodes: [
      {
        id: 'source:work-code',
        kind: 'source',
        label: 'work-code',
        project: 'work',
        source: 'work-code',
        document_id: null,
      },
    ],
    edges: [],
    next_cursor: null,
  }
  await renderApp()
  await focusWorkCodeSource()
  await screen.findByText('Document list failed (502)')
  const before = listReads
  await focusWorkCodeSource()
  await waitFor(() => expect(listReads).toBe(before + 1))
  await screen.findByText('Document list failed (502)')
  expect(screen.queryByText('Loading documents…')).toBeNull()
})
