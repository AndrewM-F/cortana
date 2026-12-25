// Shared harness for the App utility-view suites (App.utility.*.test.tsx): the
// mocked API and its per-test state, graph fixtures and the navigation helpers.
// Importing it registers the API module mock, so each suite runs in its own Bun
// process (see scripts/ci/run-js-tests.ts).
import { act } from './act'
import { afterEach, beforeEach, expect, mock } from 'bun:test'
import { cleanup, fireEvent, render, screen, waitFor, within } from './render'
import { demoEvidence, demoStatus } from '../demo/demo'
import type {
  AnswerResponse,
  BrainDocument,
  BrainDocumentPage,
  BrainGraphPage,
  BrainStatus,
  ContextBundle,
} from '../types'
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
const realApi = await import('../api/api')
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
export const contextBundle: ContextBundle = {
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
export const state = {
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
  getDocuments: null as (() => Promise<BrainDocumentPage>) | null,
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
  state.getDocuments = null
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
mock.module('../api/api', () => ({
  ...realApi,
  isDesktopApp: false,
  isDemoMode: false,
  getStatus: () => Promise.resolve(state.status),
  getDocuments: () =>
    state.getDocuments
      ? state.getDocuments()
      : Promise.resolve({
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
export const { App } = await import('../App')
export const { UtilityView } = await import('../components/UtilityView')
export const { ActivityInbox } = await import('../components/shell/ActivityInbox')
export const RAIL_LABELS = [
  'Knowledge',
  'Graph',
  'Conversations',
  'Agent tools',
  'Inbox',
  // The footer keeps one trigger for Index, support, and Settings.
  'User settings',
]
export function graphNode(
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
export function graphPageWithEnabledEdgeKinds(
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
export function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((next) => {
    resolve = next
  })
  return {
    promise,
    resolve,
  }
}
export function railButton(label: string) {
  const rail = screen.getByRole('navigation', {
    name: 'Cortana navigation',
  })
  return within(rail).getByRole('button', {
    name: label,
  })
}
// Destinations behind the rail's utilities trigger are reached through its
// menu: the trigger opens on pointerdown and an item selects on click.
export async function openSidebarDestination(label: string) {
  fireEvent.pointerDown(
    screen.getByRole('button', {
      name: 'User settings',
    })
  )
  const item = await screen.findByRole('menuitem', { name: label })
  fireEvent.click(item)
}
export async function selectHeaderAction(label: string) {
  // Menu triggers open on pointerdown. The trigger can
  // briefly be unreachable while a previous menu's aria-hidden restore lands.
  fireEvent.pointerDown(
    await screen.findByRole('button', {
      name: 'Actions',
    })
  )
  const option = await screen.findByRole('menuitem', {
    name: label,
  })
  // A menu item selects on click, which runs onSelect and closes the menu.
  fireEvent.click(option)
}
export async function renderApp() {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
}
