import { isActionDisabled } from './test/actionState'
import { act } from './test/act'
import { searchField, submitSearch } from './test/searchMenu'
import { afterEach, beforeEach, expect, mock, test } from 'bun:test'
import { cleanup, fireEvent, render, screen, waitFor, within } from 'solid-testing-library'
import { demoEvidence, demoStatus } from './demo'
import { parseBrainGraphPage } from './graphResponse'
import { HelpCenterDialog } from './components/help-center-dialog'
import { shortcutLabel } from './shortcuts'
import { answerResponse } from './test/fixtures'
import type {
  AnswerResponse,
  BrainDocument,
  BrainGraphPage,
  BrainStatus,
  ContextBundle,
  DesktopSourceJob,
} from './types'
afterEach(async () => {
  await act(async () => {
    // Stop UtilityView effects before draining pending work so a late shell
    // update cannot reach the renderer owned by the next test.
    cleanup()
    await new Promise((resolve) => setTimeout(resolve, 0))
    await Promise.resolve()
    await Promise.resolve()
  })

  // Keep mutable API fixtures isolated between tests. In particular, a test
  // that enables answer/context data must not unlock result-only navigation in
  // the next test or leak a graph page into a fresh shell.
  resetState()
})

// Capture the real api module, then register a mock that delegates every export
// to a mutable state object so each test controls the network boundary.
const realApi = await import('./api')
type GraphRequestOptions = {
  focusDocumentId?: string
  edgeKind?: BrainGraphPage['edges'][number]['kind']
  origin?: NonNullable<BrainGraphPage['edges'][number]['origin']>
  minConfidence?: number
}
type GraphRequest = {
  project?: string
  source?: string
  query?: string
  cursor?: string
  options?: GraphRequestOptions
}
const contextBundle: ContextBundle = {
  query: 'How do releases work?',
  context: demoEvidence.map((item) => item.content).join('\n\n'),
  evidence: demoEvidence,
  metrics: {
    retrieved: 4,
    included: 4,
    omitted: 0,
    estimated_tokens: 512,
    max_tokens: 8000,
  },
}
const state = {
  status: demoStatus as BrainStatus | null,
  answer: null as ((query?: string) => Promise<AnswerResponse>) | null,
  context: null as ContextBundle | null,
  getContext: null as
    | ((
        query: string,
        project?: string,
        source?: string,
        signal?: AbortSignal
      ) => Promise<ContextBundle>)
    | null,
  getDocument: null as ((id: string, signal?: AbortSignal) => Promise<BrainDocument>) | null,
  getGraph: null as
    | ((request: GraphRequest, signal?: AbortSignal) => Promise<BrainGraphPage>)
    | null,
  graphCalls: [] as GraphRequest[],
  graph: null as BrainGraphPage | null,
}
const resetState = () => {
  state.status = demoStatus
  state.answer = null
  state.context = null
  state.getContext = null
  state.getDocument = null
  state.getGraph = null
  state.graphCalls = []
  state.graph = null
}
beforeEach(() => {
  // A preceding test file can leave a renderer behind when Bun reuses the
  // worker. Start each utility test from a clean DOM and API fixture state.
  cleanup()
  resetState()
})
mock.module('./api', () => ({
  ...realApi,
  isDesktopApp: false,
  isDemoMode: false,
  getStatus: () => Promise.resolve(state.status),
  getDocuments: () =>
    Promise.resolve({
      documents: [],
      next_cursor: null,
    }),
  getAnswer: (query?: string) =>
    state.answer ? state.answer(query) : Promise.reject(new Error('Answer request failed (503)')),
  getDocument: (id: string, signal?: AbortSignal) =>
    state.getDocument
      ? state.getDocument(id, signal)
      : Promise.reject(new Error('Document unavailable')),
  getGraph: (
    project?: string,
    source?: string,
    query?: string,
    cursor?: string,
    signal?: AbortSignal,
    options?: GraphRequestOptions
  ) => {
    const request = { project, source, query, cursor, options }
    state.graphCalls.push(request)
    return state.getGraph
      ? state.getGraph(request, signal)
      : state.graph
        ? Promise.resolve(state.graph)
        : Promise.reject(new Error('Graph data unavailable'))
  },
  getContext: (query: string, project?: string, source?: string, signal?: AbortSignal) =>
    state.getContext
      ? state.getContext(query, project, source, signal)
      : state.context
        ? Promise.resolve(state.context)
        : Promise.reject(new Error('Context retrieval failed (503)')),
  getDesktopSettings: () => Promise.reject(new Error('Settings are available in Cortana Desktop')),
  getDesktopInfo: () =>
    Promise.reject(new Error('Desktop information is available in Cortana Desktop')),
}))
const { App } = await import('./App')
const { UtilityView } = await import('./components/UtilityView')
const { M7ActivityInbox } = await import('./components/m7/M7ActivityInbox')
const RAIL_LABELS = [
  'Knowledge',
  'Graph',
  'Conversations',
  'Agent tools',
  'Inbox',
  // The footer keeps one trigger for Index, support, and Settings.
  'User settings',
]
function graphNode(
  project: string,
  id: string,
  kind: BrainGraphPage['nodes'][number]['kind'],
  label: string,
  source: string | null,
  document_id: string | null
): BrainGraphPage['nodes'][number] {
  return {
    id,
    kind,
    label,
    project,
    source,
    document_id,
    canonical_record_id: document_id ?? label,
    contract_version: 'cortana.knowledge-graph.v1',
    updated_at: '2026-11-08T12:00:00Z',
    acl: [],
    content_revision: 'revision',
    lifecycle_status: 'active',
  }
}
function graphPageWithEnabledEdgeKinds(
  enabled_edge_kinds: BrainGraphPage['edges'][number]['kind'][] | undefined,
  label = 'Test document'
): BrainGraphPage {
  return {
    nodes: [graphNode('work', 'document:test', 'document', label, 'work-code', 'test')],
    edges: [],
    next_cursor: null,
    ...(enabled_edge_kinds === undefined
      ? {}
      : {
          derivation: {
            version: 'v1',
            mode: 'request-derived' as const,
            semantic_neighbors_enabled: false,
            enabled_edge_kinds,
            disabled_edge_kinds: [],
            rebuild_required: false,
            failures: [],
          },
        }),
  }
}
function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((next) => {
    resolve = next
  })
  return {
    promise,
    resolve,
  }
}
function railButton(label: string) {
  const rail = screen.getByRole('navigation', {
    name: 'Cortana navigation',
  })
  return within(rail).getByRole('button', {
    name: label,
  })
}
// Destinations behind the rail's utilities trigger are reached through its
// menu: Kobalte opens the trigger on pointerdown and selects an item on
// pointerup.
async function openSidebarDestination(label: string) {
  fireEvent.pointerDown(
    screen.getByRole('button', {
      name: 'User settings',
    })
  )
  const item = await screen.findByRole('menuitem', { name: label })
  fireEvent.pointerUp(item)
}
async function selectHeaderAction(label: string) {
  // Kobalte menu triggers open on pointerdown, not click. The trigger can
  // briefly be unreachable while a previous menu's aria-hidden restore lands.
  fireEvent.pointerDown(
    await screen.findByRole('button', {
      name: 'Actions',
    })
  )
  const option = await screen.findByRole('menuitem', {
    name: label,
  })
  // Kobalte menu items select on pointerup, which runs onSelect and closes.
  fireEvent.pointerUp(option)
}
async function renderApp() {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
}
test('every sidebar destination is enabled and the persistent search remains available', async () => {
  await renderApp()
  for (const label of RAIL_LABELS) {
    const button = railButton(label)
    expect(isActionDisabled(button)).toBe(false)
    expect(button.tagName).toBe('BUTTON')
  }
  expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
})
test('the rail utilities menu keeps the footer destinations one step away', async () => {
  await renderApp()
  // The menu is the only place Index, support, and Settings live now, so each
  // remains reachable from the single trigger.
  fireEvent.pointerDown(
    screen.getByRole('button', {
      name: 'User settings',
    })
  )
  const items = await screen.findAllByRole('menuitem')
  // The shared account menu puts Cortana's index first, followed by support,
  // about, feedback, and settings. Desktop updates are omitted in web mode.
  expect(items.map((item) => item.textContent)).toEqual([
    'Index',
    'About',
    'Help Center',
    'Send Feedback',
    'Settings' + shortcutLabel('MOD,'),
  ])
  fireEvent.pointerUp(screen.getByRole('menuitem', { name: 'Index' }))
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Index',
      })
    ).toBeTruthy()
  )
  expect(screen.queryAllByRole('menuitem')).toHaveLength(0)
})
test('titlebar controls perform real navigation actions', async () => {
  state.answer = () => Promise.resolve(answerResponse)
  await renderApp()
  await selectHeaderAction('Filter documents')
  // Kobalte defers both focus restoration and its aria-hidden cleanup past the
  // select event; assert the behavior directly — focus must land on the
  // filter once the menu has fully dismissed.
  await waitFor(
    () => {
      const filter = document.getElementById('document-filter')
      expect(filter !== null && document.activeElement === filter).toBe(true)
    },
    {
      timeout: 3_000,
    }
  )
  await selectHeaderAction('Open conversations')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Conversations',
      })
    ).toBeTruthy()
  )
})
test('the global search shortcut leaves Settings through shared navigation', async () => {
  await renderApp()
  fireEvent.keyDown(window, { key: ',', metaKey: true })
  await waitFor(() =>
    expect(screen.getByRole('heading', { name: 'Desktop settings' })).toBeTruthy()
  )

  const shortcut = new KeyboardEvent('keydown', {
    key: 'k',
    metaKey: true,
    bubbles: true,
    cancelable: true,
  })
  window.dispatchEvent(shortcut)

  await waitFor(() =>
    expect(screen.queryByRole('heading', { name: 'Desktop settings' })).toBeNull()
  )
  expect(railButton('Knowledge').hasAttribute('data-active')).toBe(true)
  expect(shortcut.defaultPrevented).toBe(true)
})
test('the shared search shortcut remains global while app shortcuts ignore text input', async () => {
  await renderApp()
  fireEvent.click(screen.getByRole('button', { name: 'Search and reflect' }))
  const input = await screen.findByLabelText('Search your knowledge')

  const commandShortcut = new KeyboardEvent('keydown', {
    key: 'p',
    metaKey: true,
    bubbles: true,
    cancelable: true,
  })
  input.dispatchEvent(commandShortcut)
  expect(commandShortcut.defaultPrevented).toBe(false)
  expect(screen.queryByRole('dialog', { name: 'Cortana command palette' })).toBeNull()

  const searchShortcut = new KeyboardEvent('keydown', {
    key: 'k',
    metaKey: true,
    bubbles: true,
    cancelable: true,
  })
  input.dispatchEvent(searchShortcut)
  expect(searchShortcut.defaultPrevented).toBe(true)
})
test('navigation and source-header actions use the shared icon-button primitive', async () => {
  await renderApp()
  for (const label of ['Add source', 'Source settings']) {
    expect(
      screen
        .getByRole('button', {
          name: label,
        })
        .getAttribute('aria-label')
    ).toBeTruthy()
  }
  expect(
    screen
      .getByRole('button', {
        name: 'Actions',
      })
      .getAttribute('aria-haspopup')
  ).toBe('true')
})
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
  expect(
    within(screen.getByRole('alert')).getByRole('heading', {
      name: 'Graph unavailable',
    })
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
test('Graph expands to full width and hides the source and context panels', async () => {
  await renderApp()

  // The tablet document layout keeps sources inline and context in its Sheet.
  expect(document.querySelector('[data-m7-source-panel]')).toBeTruthy()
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
  expect(document.querySelector('[data-m7-source-panel]')?.tagName ?? null).toBeNull()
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
  await waitFor(() => expect(document.querySelector('[data-m7-source-panel]')).toBeTruthy())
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
  expect(document.querySelector('[data-m7-source-panel]')?.tagName ?? null).toBeNull()
  fireEvent.click(railButton('Knowledge'))
  await waitFor(() => expect(document.querySelector('[data-m7-source-panel]')).toBeTruthy())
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
    const evidenceButton = screen.getByRole('button', {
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
      screen.getByRole('heading', {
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
    fireEvent.change(screen.getByRole('combobox', { name: 'Filter graph relationship origin' }), {
      target: { value: 'inferred' },
    })
    await waitFor(() => expect(state.graphCalls.at(-1)?.options?.origin).toBe('inferred'))
    fireEvent.change(screen.getByRole('combobox', { name: 'Filter graph minimum confidence' }), {
      target: { value: '0.75' },
    })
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
    screen.getByRole('button', {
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
    screen.getByRole('heading', {
      level: 1,
      name: 'Old notes',
    })
  ).toBeTruthy()
})
test('Inbox renders current sync attention and a truthful idle empty state', async () => {
  // The demo status contains a budget-exceeded sync run that needs attention.
  await renderApp()
  fireEvent.click(railButton('Inbox'))
  await screen.findByRole('heading', {
    level: 1,
    name: 'Inbox',
  })
  expect(screen.getByText('community-discord')).toBeTruthy()
  expect(screen.getByText('Budget exceeded')).toBeTruthy()
  // A clean sync run must not be listed as attention.
  expect(screen.queryByText('Succeeded')).toBeNull()

  // An idle index renders the truthful empty state instead of fabricated history.
  cleanup()
  state.status = {
    ...demoStatus,
    sync_runs: [],
  }
  await renderApp()
  fireEvent.click(railButton('Inbox'))
  await waitFor(() => expect(screen.getByText('No sync attention')).toBeTruthy())
  expect(
    screen.getByRole('button', {
      name: 'Open settings',
    })
  ).toBeTruthy()
})
test('shadcn Inbox shares the responsive utility-page spacing contract', () => {
  render(() => <M7ActivityInbox status={demoStatus} sourceJobs={[]} onOpenSettings={() => {}} />)
  const inbox = screen
    .getByRole('heading', {
      level: 1,
      name: 'Inbox',
    })
    .closest('.utility-view')
  expect(inbox?.className).toContain('utility-view')
  expect(inbox?.querySelector('[data-slot="page-header"]')).toBeTruthy()
  expect(inbox?.querySelector('[data-m7-activity-body][data-utility-body]')).toBeTruthy()
  expect(inbox?.querySelector('[data-slot="card-title"]')?.textContent).toContain(
    'community-discord'
  )
  expect(screen.getByRole('heading', { level: 2, name: 'Sync attention' })).toBeTruthy()
  expect(inbox?.querySelector('[data-slot="card-description"]')?.textContent).toContain('started')
  expect(inbox?.querySelector('.max-w-5xl')).toBeNull()
})
test('Inbox shows an indeterminate bar for a running sync without a document budget', () => {
  const status = {
    ...demoStatus,
    sync_runs: [
      {
        ...demoStatus.sync_runs[0],
        source: 'unbounded-drive',
        status: 'running' as const,
        completed_at: null,
        budget_documents: 0,
      },
    ],
  }
  render(() => <M7ActivityInbox status={status} sourceJobs={[]} onOpenSettings={() => {}} />)
  const bar = screen.getByRole('progressbar', { name: 'unbounded-drive sync progress' })
  expect(bar.querySelector('.animate-indeterminate')).toBeTruthy()
})
test('Inbox does not claim clean sync history while runtime status is unavailable', () => {
  let retries = 0
  render(() => (
    <M7ActivityInbox
      status={null}
      statusError="Runtime status unavailable"
      sourceJobs={[]}
      onOpenSettings={() => {}}
      onRetryStatus={() => {
        retries += 1
      }}
    />
  ))
  expect(screen.getByText('Sync health unavailable')).toBeTruthy()
  expect(screen.getByText('Runtime status unavailable')).toBeTruthy()
  expect(screen.queryByText('No sync attention')).toBeNull()
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Retry status',
    })
  )
  expect(retries).toBe(1)
})
test('Inbox retains terminal source-job history after the job stops running', () => {
  const job: DesktopSourceJob = {
    id: 'source-1',
    operation: 'validation',
    source: 'work-code',
    kind: 'filesystem',
    project: 'work',
    acl: ['work'],
    status: 'failed',
    summary: 'Connector validation failed.',
    log: 'permission denied',
    started_at_unix_seconds: 1_785_000_000,
    completed_at_unix_seconds: 1_785_000_012,
    exit_code: 1,
    retryable: true,
    writes_indexed_data: false,
    budget: null,
  }
  render(() => (
    <M7ActivityInbox
      status={{
        ...demoStatus,
        sync_runs: [],
      }}
      sourceJobs={[job]}
      sourceJobError="Source job cancellation failed"
      onOpenSettings={() => {}}
    />
  ))
  expect(screen.getByText('Recent source jobs')).toBeTruthy()
  expect(screen.getByText('work-code · Budget validation')).toBeTruthy()
  expect(screen.getByText('Failed')).toBeTruthy()
  expect(screen.getByText('Completed in 12 seconds')).toBeTruthy()
  fireEvent.click(screen.getByText('View job log'))
  expect(screen.getByText('permission denied')).toBeTruthy()
  expect(screen.getByText('Source jobs unavailable')).toBeTruthy()
  expect(screen.getByText('Source job cancellation failed')).toBeTruthy()
})
test('Inbox keeps a cancelling source job visibly in progress until it exits', () => {
  const job: DesktopSourceJob = {
    id: 'source-cancelling',
    operation: 'trial-sync',
    source: 'work-code',
    kind: 'filesystem',
    project: 'work',
    acl: ['work'],
    status: 'cancelling',
    summary: 'Cancelling source trial-sync…',
    log: '',
    started_at_unix_seconds: 1_785_000_000,
    completed_at_unix_seconds: null,
    exit_code: null,
    retryable: false,
    writes_indexed_data: true,
    budget: null,
  }
  render(() => (
    <M7ActivityInbox
      status={{
        ...demoStatus,
        sync_runs: [],
      }}
      sourceJobs={[job]}
      onOpenSettings={() => {}}
      onCancelSourceJob={() => {}}
    />
  ))
  expect(screen.getByText('Cancelling…')).toBeTruthy()
  expect(
    isActionDisabled(
      screen.getByRole('button', {
        name: 'Cancel work work-code trial-sync',
      })
    )
  ).toBe(true)
})
test('Index renders live BrainStatus metrics and a truthful loading empty state', async () => {
  await renderApp()
  await openSidebarDestination('Index')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Index',
      })
    ).toBeTruthy()
  )

  // Real metric content from the current status snapshot.
  expect(screen.getByText('9,834')).toBeTruthy()
  expect(screen.getByText('128,412')).toBeTruthy()
  expect(screen.getByText('42,891 entries')).toBeTruthy()
  expect(screen.getByText('synthesized')).toBeTruthy()

  // Without a status error, the shell is still waiting for the runtime rather
  // than claiming that the index is offline.
  cleanup()
  state.status = null
  await renderApp()
  await openSidebarDestination('Index')
  await waitFor(() => expect(screen.getByText('Loading index')).toBeTruthy())
  expect(screen.getByText('Open settings')).toBeTruthy()
})
test('Agent tools prompts retrieval and then shows the generated context metrics', async () => {
  await renderApp()
  fireEvent.click(railButton('Agent tools'))
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Agent tools',
      })
    ).toBeTruthy()
  )

  // No bundle has been generated yet: the view clearly prompts retrieval.
  expect(screen.getByText('No context generated yet')).toBeTruthy()
  expect(
    screen.getByRole('button', {
      name: 'Retrieve context',
    })
  ).toBeTruthy()
  // The agent context window reflects the real current session state.
  expect(screen.getByText(/tokens assembled from the active query/)).toBeTruthy()

  // Retrieval succeeds and the generated bundle's real metrics render.
  state.context = contextBundle
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Retrieve context',
    })
  )
  await waitFor(() => expect(screen.getByText('Retrieved')).toBeTruthy())
  expect(screen.getByText('512')).toBeTruthy()
  expect(screen.getByText('8,000')).toBeTruthy()
  expect(screen.getByText('Deployment playbook')).toBeTruthy()
  expect(screen.getByText('How do releases work?')).toBeTruthy()
})
test('Agent tools copies the exact generated context bundle for local agent handoff', async () => {
  let copiedText = ''
  const originalClipboard = navigator.clipboard
  Object.defineProperty(navigator, 'clipboard', {
    value: {
      writeText: (value: string) => {
        copiedText = value
        return Promise.resolve()
      },
    },
    configurable: true,
  })
  try {
    render(() => (
      <UtilityView
        kind="agent-tools"
        status={demoStatus}
        query={contextBundle.query}
        answer={answerResponse}
        evidence={contextBundle.evidence}
        loading={false}
        error=""
        contextBundle={contextBundle}
        contextLoading={false}
        contextError=""
        contextTokens={contextBundle.metrics.estimated_tokens}
        onSearchFocus={() => {}}
        onRetrieveContext={() => {}}
        onOpenSettings={() => {}}
      />
    ))
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Copy MCP-equivalent context',
      })
    )
    await waitFor(() => expect(screen.getByText('Context copied')).toBeTruthy())
    expect(copiedText).toBe(contextBundle.context)
  } finally {
    Object.defineProperty(navigator, 'clipboard', {
      value: originalClipboard,
      configurable: true,
    })
  }
})
test('Conversations shows the session state and offers search focus', async () => {
  await renderApp()
  fireEvent.click(railButton('Conversations'))
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Conversations',
      })
    ).toBeTruthy()
  )

  // No question has been answered yet: truthful empty state with search focus.
  expect(screen.getByText('No conversation yet')).toBeTruthy()
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Search the brain',
    })
  )
  // Compare nodes by identity so retries do not serialize the whole DOM.
  await waitFor(() => {
    const input = screen.queryByLabelText('Search your knowledge')
    expect(input !== null && document.activeElement === input).toBe(true)
  })

  // After a successful search, the current query/answer/evidence state renders.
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
  fireEvent.click(railButton('Conversations'))
  await waitFor(() => expect(screen.getByText('4 cited passages')).toBeTruthy())
  expect(screen.getByText(/Merge short-lived changes into main/)).toBeTruthy()
  expect(screen.getByText('How do releases work?')).toBeTruthy()
})
test('the help dialog composes project links from the shared help page', () => {
  render(() => <HelpCenterDialog open onClose={() => {}} />)
  const dialog = screen.getByRole('dialog', { name: 'Help Center' })
  const openProject = within(dialog).getByRole('link', {
    name: /GitHub project/,
  })
  expect(openProject.getAttribute('href')).toBe('https://github.com/adea-ai/cortana')
})
test('Conversations separates the unreachable-brain error from the offline hint', () => {
  render(() => (
    <UtilityView
      kind="conversations"
      status={null}
      query="release"
      answer={null}
      evidence={[]}
      loading={false}
      error="Failed to fetch"
      contextBundle={null}
      contextLoading={false}
      contextError=""
      contextTokens={0}
      onSearchFocus={() => {}}
      onRetrieveContext={() => {}}
      onOpenSettings={() => {}}
    />
  ))
  expect(screen.getByText('The brain is unreachable')).toBeTruthy()
  expect(
    screen.getByText('Failed to fetch. Start the Rust API or add ?demo=1 to preview the workspace.')
  ).toBeTruthy()
  // An error that already ends a sentence is not given a second stop.
  cleanup()
  render(() => (
    <UtilityView
      kind="conversations"
      status={null}
      query="release"
      answer={null}
      evidence={[]}
      loading={false}
      error="Answer request failed (503)."
      contextBundle={null}
      contextLoading={false}
      contextError=""
      contextTokens={0}
      onSearchFocus={() => {}}
      onRetrieveContext={() => {}}
      onOpenSettings={() => {}}
    />
  ))
  expect(
    screen.getByText(
      'Answer request failed (503). Start the Rust API or add ?demo=1 to preview the workspace.'
    )
  ).toBeTruthy()
})
test('shadcn conversations compose cards and actions from the generated primitives', () => {
  render(() => (
    <UtilityView
      kind="conversations"
      status={demoStatus}
      query={answerResponse.query}
      answer={answerResponse}
      evidence={demoEvidence}
      loading={false}
      error=""
      contextBundle={null}
      contextLoading={false}
      contextError=""
      contextTokens={0}
      onSearchFocus={() => {}}
      onRetrieveContext={() => {}}
      onOpenSettings={() => {}}
    />
  ))
  expect(document.querySelector('[data-m7-utility-view="conversations"]')).toBeTruthy()
  expect(document.querySelector('[data-slot="card"]')).toBeTruthy()
  expect(
    screen
      .getByRole('button', {
        name: 'Search the brain',
      })
      .getAttribute('type')
  ).toBe('button')
})
test('search history arrows navigate previous and next queries', async () => {
  state.answer = (query?: string) =>
    Promise.resolve({
      ...answerResponse,
      query: query || answerResponse.query,
      answer: `Answer for ${query || answerResponse.query}`,
    })
  render(() => <App />)
  const submit = submitSearch
  submit('release cadence')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'release cadence',
      })
    ).toBeTruthy()
  )
  submit('desktop status')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'desktop status',
      })
    ).toBeTruthy()
  )
  const previous = screen.getByRole('button', {
    name: 'Previous search query',
  })
  const next = screen.getByRole('button', {
    name: 'Next search query',
  })
  expect(isActionDisabled(previous)).toBe(false)
  expect(isActionDisabled(next)).toBe(true)
  fireEvent.click(previous)
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'release cadence',
      })
    ).toBeTruthy()
  )
  expect(searchField().value).toBe('release cadence')
  expect(isActionDisabled(next)).toBe(false)
  fireEvent.click(next)
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'desktop status',
      })
    ).toBeTruthy()
  )
})
test('Help lists the real keyboard shortcuts and project links', async () => {
  state.answer = () => Promise.resolve(answerResponse)
  await renderApp()
  await openSidebarDestination('Help Center')
  const dialog = await screen.findByRole('dialog', { name: 'Help Center' })
  expect(within(dialog).getByText('Open the search menu')).toBeTruthy()
  expect(within(dialog).getByText('Toggle the command palette')).toBeTruthy()
  expect(within(dialog).getByText('Open the document filter')).toBeTruthy()
  expect(within(dialog).getByText('Close panels and the palette')).toBeTruthy()
  const project = within(dialog).getByRole('link', {
    name: /GitHub project/,
  })
  expect(project.getAttribute('href')).toBe('https://github.com/adea-ai/cortana')
  const docs = within(dialog).getByRole('link', {
    name: /Documentation/,
  })
  expect(docs.getAttribute('href')).toBe('https://github.com/adea-ai/cortana/tree/main/docs')
  // Without the desktop bridge the links stay plain anchors, not intercepted.
  expect(docs.getAttribute('rel')).toContain('noopener')

  const searchShortcutLabel = within(dialog).getByText('Open the search menu')
  const searchShortcutRow = searchShortcutLabel.closest('li')
  expect(searchShortcutRow).toBeTruthy()
  const displayedSearchKeys = Array.from(searchShortcutRow!.querySelectorAll('kbd')).map((key) =>
    key.textContent?.trim()
  )
  const modifier = shortcutLabel('MOD')
  expect(displayedSearchKeys).toEqual([modifier, 'K'])

  const searchShortcut = new KeyboardEvent('keydown', {
    key: 'k',
    metaKey: modifier === '⌘',
    ctrlKey: modifier === 'Ctrl',
    bubbles: true,
    cancelable: true,
  })
  window.dispatchEvent(searchShortcut)

  expect(searchShortcut.defaultPrevented).toBe(true)
  const searchInput = await screen.findByLabelText('Search your knowledge')
  await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Help Center' })).toBeNull())
  await waitFor(() => expect(document.activeElement).toBe(searchInput))
})
test('web support links treat noopener popups returning null as successful opens', async () => {
  const originalOpen = Object.getOwnPropertyDescriptor(window, 'open')
  const openedUrls: string[] = []
  Object.defineProperty(window, 'open', {
    configurable: true,
    value: (url: string) => {
      openedUrls.push(url)
      return null
    },
  })
  try {
    await renderApp()
    await openSidebarDestination('Send Feedback')
    await waitFor(() => expect(openedUrls).toHaveLength(1))
    expect(openedUrls[0]).toContain('https://github.com/adea-ai/cortana/issues/new?')
    expect(screen.queryByRole('alert') === null).toBe(true)

    await openSidebarDestination('About')
    const about = await screen.findByRole('dialog', { name: 'About Cortana' })
    fireEvent.click(within(about).getByRole('link', { name: 'View source' }))
    await waitFor(() => expect(openedUrls).toHaveLength(2))
    expect(openedUrls[1]).toBe('https://github.com/adea-ai/cortana')
    expect(screen.queryByRole('alert') === null).toBe(true)
  } finally {
    if (originalOpen) Object.defineProperty(window, 'open', originalOpen)
    else Reflect.deleteProperty(window, 'open')
  }
})
