import { afterEach, expect, spyOn, test } from 'bun:test'
import { cleanup, fireEvent, render, screen, waitFor } from 'solid-testing-library'
import { createSignal } from 'solid-js'
import { createStore } from 'solid-js/store'

import KnowledgeGraphView from './KnowledgeGraphView'
import type { BrainGraphPage } from '../types'

afterEach(cleanup)

type GraphEdge = BrainGraphPage['edges'][number]

class MeasuredEdges extends Array<GraphEdge> {
  static someCalls = 0
  static predicateCalls = 0
  static targetReads = 0

  static override get [Symbol.species](): ArrayConstructor {
    return MeasuredEdges as unknown as ArrayConstructor
  }

  override some(
    predicate: (value: GraphEdge, index: number, array: GraphEdge[]) => unknown,
    thisArg?: unknown
  ): boolean {
    MeasuredEdges.someCalls += 1
    return super.some((edge, index, array) => {
      MeasuredEdges.predicateCalls += 1
      return predicate.call(thisArg, edge, index, array)
    })
  }
}

function makeEdge(source: string, target: string): GraphEdge {
  return {
    source,
    get target() {
      MeasuredEdges.targetReads += 1
      return target
    },
    kind: 'references',
  }
}

function expectBoundedTargetReads(edgeCount: number, readsPerEdge: number) {
  expect(MeasuredEdges.targetReads).toBeLessThanOrEqual(edgeCount * readsPerEdge)
}

function graphWithEdges(
  edges: GraphEdge[],
  derivation?: BrainGraphPage['derivation']
): BrainGraphPage {
  return {
    nodes: Array.from({ length: 12 }, (_, index) => ({
      id: `node-${String(index).padStart(2, '0')}`,
      kind: 'document',
      label: `Node ${String(index).padStart(2, '0')}`,
      project: 'test',
      source: null,
      document_id: `document-${index}`,
    })),
    edges: new MeasuredEdges(...edges),
    next_cursor: null,
    ...(derivation ? { derivation } : {}),
  }
}

function graphDerivation(
  enabled_edge_kinds: BrainGraphPage['edges'][number]['kind'][]
): NonNullable<BrainGraphPage['derivation']> {
  return {
    version: 'v1',
    mode: 'request-derived',
    semantic_neighbors_enabled: false,
    enabled_edge_kinds,
    disabled_edge_kinds: [],
    rebuild_required: false,
    failures: [],
  }
}

test('does not scan graph nodes for an absent selection', async () => {
  class MeasuredNodes extends Array<BrainGraphPage['nodes'][number]> {
    static findCalls = 0
  }
  Object.defineProperty(MeasuredNodes.prototype, 'find', {
    value(this: MeasuredNodes, ...args: unknown[]) {
      MeasuredNodes.findCalls += 1
      return Reflect.apply(Array.prototype.find, this, args)
    },
  })
  const graph = graphWithEdges([])
  graph.nodes = MeasuredNodes.from(
    Array.from({ length: 512 }, (_, index) => ({
      id: `scan-${index}`,
      kind: 'document' as const,
      label: `Scan document ${index}`,
      project: 'test',
      source: null,
      document_id: `document-${index}`,
    }))
  )
  MeasuredNodes.findCalls = 0
  render(() => (
    <KnowledgeGraphView
      graph={graph}
      graphLoading={false}
      graphAppendLoading={false}
      graphError=""
      evidence={[]}
      onSelectDocument={() => {}}
      graphFocused={false}
      graphEdgeKind="all"
      graphOrigin="all"
      graphCanGoBack={false}
      graphCanGoForward={false}
      graphMinConfidence={null}
    />
  ))
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Open document: Scan document 0' })).toBeTruthy()
  )
  expect(MeasuredNodes.findCalls).toBe(0)
  fireEvent.click(screen.getByRole('button', { name: 'Open document: Scan document 0' }))
  expect(MeasuredNodes.findCalls).toBeGreaterThan(0)
  expect(document.querySelector('.graph-view')?.getAttribute('data-selected')).toBe('true')
  fireEvent.input(screen.getByRole('searchbox', { name: 'Filter graph nodes' }), {
    target: { value: 'Scan document 1' },
  })
  await waitFor(() =>
    expect(document.querySelector('.graph-view')?.hasAttribute('data-selected')).toBe(false)
  )
})

test('keeps search query normalization bounded for a large graph', async () => {
  const graph = graphWithEdges([])
  graph.nodes = Array.from({ length: 512 }, (_, index) => ({
    id: `large-${index}`,
    kind: 'document' as const,
    label: index === 0 ? 'Needle document' : `Document ${index}`,
    project: 'project',
    source: null,
    document_id: `document-${index}`,
  }))
  const original = String.prototype.toLocaleLowerCase
  let queryNormalizations = 0
  const lowerCase = spyOn(String.prototype, 'toLocaleLowerCase').mockImplementation(function (
    this: string,
    ...locales
  ) {
    if (String(this) === 'Needle') queryNormalizations += 1
    return original.apply(this, locales)
  })
  try {
    render(() => (
      <KnowledgeGraphView
        graph={graph}
        graphLoading={false}
        graphAppendLoading={false}
        graphError=""
        evidence={[]}
        onSelectDocument={() => {}}
        graphFocused={false}
        graphEdgeKind="all"
        graphOrigin="all"
        graphCanGoBack={false}
        graphCanGoForward={false}
        graphMinConfidence={null}
      />
    ))
    fireEvent.input(screen.getByRole('searchbox', { name: 'Filter graph nodes' }), {
      target: { value: ' Needle ' },
    })
    await waitFor(() =>
      expect(screen.getByRole('status').textContent).toContain('1 of 1 matching 512')
    )
    expect(queryNormalizations).toBeLessThan(10)
    fireEvent.input(screen.getByRole('searchbox', { name: 'Filter graph nodes' }), {
      target: { value: ' DOCUMENT 511 ' },
    })
    await waitFor(() => expect(screen.getByText('Document 511')).toBeTruthy())
  } finally {
    lowerCase.mockRestore()
  }
})

test('reuses normalized node fields while searching and refreshes them when graph data changes', async () => {
  const graph = graphWithEdges([])
  graph.nodes = [{ ...graph.nodes[0]!, label: 'Watch Alpha', project: 'Project Z' }]
  const [currentGraph, setCurrentGraph] = createSignal(graph)
  const original = String.prototype.toLocaleLowerCase
  const reads = new Map<string, number>()
  const lowerCase = spyOn(String.prototype, 'toLocaleLowerCase').mockImplementation(function (
    this: string,
    ...locales
  ) {
    const value = String(this)
    if (value === 'Watch Alpha' || value === 'Watch Beta')
      reads.set(value, (reads.get(value) ?? 0) + 1)
    return original.apply(this, locales)
  })
  try {
    render(() => (
      <KnowledgeGraphView
        graph={currentGraph()}
        graphLoading={false}
        graphAppendLoading={false}
        graphError=""
        evidence={[]}
        onSelectDocument={() => {}}
        graphFocused={false}
        graphEdgeKind="all"
        graphOrigin="all"
        graphCanGoBack={false}
        graphCanGoForward={false}
        graphMinConfidence={null}
      />
    ))
    const input = screen.getByRole('searchbox', { name: 'Filter graph nodes' }) as HTMLInputElement
    expect(reads.has('Watch Alpha')).toBe(false)
    fireEvent.input(input, { target: { value: 'alp' } })
    await waitFor(() =>
      expect(screen.getByRole('status').textContent).toContain('1 of 1 matching 1')
    )
    fireEvent.input(input, { target: { value: 'alpha' } })
    await waitFor(() => expect(input.value).toBe('alpha'))
    fireEvent.input(input, { target: { value: 'PROJECT Z' } })
    await waitFor(() =>
      expect(screen.getByRole('status').textContent).toContain('1 of 1 matching 1')
    )
    fireEvent.input(input, { target: { value: 'alpha project' } })
    await waitFor(() => expect(screen.getByText('No matching graph nodes')).toBeTruthy())
    expect(reads.get('Watch Alpha')).toBe(1)

    fireEvent.input(input, { target: { value: '' } })
    fireEvent.input(input, { target: { value: 'alpha' } })
    await waitFor(() =>
      expect(screen.getByRole('status').textContent).toContain('1 of 1 matching 1')
    )
    expect(reads.get('Watch Alpha')).toBe(2)

    setCurrentGraph({ ...graph, nodes: [{ ...graph.nodes[0]!, label: 'Watch Beta' }] })
    fireEvent.input(input, { target: { value: 'beta' } })
    await waitFor(() =>
      expect(screen.getByRole('status').textContent).toContain('1 of 1 matching 1')
    )
    expect(reads.get('Watch Beta')).toBe(1)
  } finally {
    lowerCase.mockRestore()
  }
})

test('normalizes later fields only when earlier fields do not match', async () => {
  const graph = graphWithEdges([])
  graph.nodes = Array.from({ length: 256 }, (_, index) => ({
    id: `lazy-${index}`,
    kind: 'document' as const,
    label: `Document ${index}`,
    project: 'FIND PROJECT',
    source: null,
    document_id: `document-${index}`,
  }))
  const original = String.prototype.toLocaleLowerCase
  let projectNormalizations = 0
  const lowerCase = spyOn(String.prototype, 'toLocaleLowerCase').mockImplementation(function (
    this: string,
    ...locales
  ) {
    if (String(this) === 'FIND PROJECT') projectNormalizations += 1
    return original.apply(this, locales)
  })
  try {
    render(() => (
      <KnowledgeGraphView
        graph={graph}
        graphLoading={false}
        graphAppendLoading={false}
        graphError=""
        evidence={[]}
        onSelectDocument={() => {}}
        graphFocused={false}
        graphEdgeKind="all"
        graphOrigin="all"
        graphCanGoBack={false}
        graphCanGoForward={false}
        graphMinConfidence={null}
      />
    ))
    const input = screen.getByRole('searchbox', { name: 'Filter graph nodes' })
    fireEvent.input(input, { target: { value: 'doc' } })
    await waitFor(() =>
      expect(screen.getByRole('status').textContent).toContain('of 256 matching 256')
    )
    expect(projectNormalizations).toBe(0)

    fireEvent.input(input, { target: { value: 'find pro' } })
    await waitFor(() =>
      expect(screen.getByRole('status').textContent).toContain('of 256 matching 256')
    )
    expect(projectNormalizations).toBe(256)
    fireEvent.input(input, { target: { value: 'find project' } })
    await waitFor(() =>
      expect(screen.getByRole('status').textContent).toContain('of 256 matching 256')
    )
    expect(projectNormalizations).toBe(256)
  } finally {
    lowerCase.mockRestore()
  }
})

test('updates active search results when a reactive graph node changes in place', async () => {
  const initial = graphWithEdges([])
  initial.nodes = [{ ...initial.nodes[0]!, label: 'Old title' }]
  const [graph, setGraph] = createStore(initial)
  render(() => (
    <KnowledgeGraphView
      graph={graph}
      graphLoading={false}
      graphAppendLoading={false}
      graphError=""
      evidence={[]}
      onSelectDocument={() => {}}
      graphFocused={false}
      graphEdgeKind="all"
      graphOrigin="all"
      graphCanGoBack={false}
      graphCanGoForward={false}
      graphMinConfidence={null}
    />
  ))
  const input = screen.getByRole('searchbox', { name: 'Filter graph nodes' })
  fireEvent.input(input, { target: { value: 'old title' } })
  await waitFor(() => expect(screen.getByRole('status').textContent).toContain('1 of 1 matching 1'))
  setGraph('nodes', 0, 'label', 'New title')
  await waitFor(() => expect(screen.getByText('No matching graph nodes')).toBeTruthy())
  fireEvent.input(input, { target: { value: 'new title' } })
  await waitFor(() => expect(screen.getByRole('status').textContent).toContain('1 of 1 matching 1'))
})

test('relationship options follow enabled graph kinds and preserve the selected filter on revalidation', async () => {
  const [currentGraph, setCurrentGraph] = createSignal(
    graphWithEdges([], graphDerivation(['imports', 'semantically-related']))
  )
  const [kind, setKind] = createSignal<BrainGraphPage['edges'][number]['kind'] | 'all'>('all')

  render(() => (
    <KnowledgeGraphView
      graph={currentGraph()}
      graphLoading={false}
      graphAppendLoading={false}
      graphError=""
      evidence={[]}
      onSelectDocument={() => {}}
      graphFocused={false}
      graphEdgeKind={kind()}
      onGraphEdgeKindChange={setKind}
      graphOrigin="all"
      graphCanGoBack={false}
      graphCanGoForward={false}
      graphMinConfidence={null}
    />
  ))

  const select = screen.getByRole('combobox', {
    name: 'Filter graph relationships',
  }) as HTMLSelectElement
  expect(select.querySelector('option[value="imports"]')).not.toBeNull()
  expect(select.querySelector('option[value="semantically-related"]')).not.toBeNull()
  expect(select.querySelector('option[value="contains"]')).toBeNull()

  fireEvent.change(select, { target: { value: 'imports' } })
  await waitFor(() => expect(select.value).toBe('imports'))

  setCurrentGraph(graphWithEdges([], graphDerivation(['calls', 'imports'])))
  await waitFor(() => expect(select.querySelector('option[value="calls"]')).not.toBeNull())
  expect(select.value).toBe('imports')
  expect(select.querySelector('option[value="semantically-related"]')).toBeNull()
})

test('legacy, empty, and malformed edge-kind metadata use safe relationship options', async () => {
  const [currentGraph, setCurrentGraph] = createSignal(graphWithEdges([]))
  render(() => (
    <KnowledgeGraphView
      graph={currentGraph()}
      graphLoading={false}
      graphAppendLoading={false}
      graphError=""
      evidence={[]}
      onSelectDocument={() => {}}
      graphFocused={false}
      graphEdgeKind="all"
      graphOrigin="all"
      graphCanGoBack={false}
      graphCanGoForward={false}
      graphMinConfidence={null}
    />
  ))

  const select = screen.getByRole('combobox', {
    name: 'Filter graph relationships',
  }) as HTMLSelectElement
  expect(select.querySelector('option[value="contains"]')).not.toBeNull()
  expect(select.querySelector('option[value="imports"]')).toBeNull()

  setCurrentGraph(
    graphWithEdges([], {
      enabled_edge_kinds: ['unknown'],
    } as unknown as BrainGraphPage['derivation'])
  )
  await waitFor(() => expect(select.querySelector('option[value="contains"]')).not.toBeNull())
  expect(select.querySelector('option[value="imports"]')).toBeNull()

  setCurrentGraph(graphWithEdges([], graphDerivation([])))
  await waitFor(() => expect(select.querySelectorAll('option')).toHaveLength(1))
})

test('indexes dense visible edge targets and updates them with graph and node filters', async () => {
  const nodeIds = Array.from({ length: 12 }, (_, index) => `node-${String(index).padStart(2, '0')}`)
  const denseEdges = nodeIds.flatMap((target) =>
    nodeIds.filter((source) => source !== target).map((source) => makeEdge(source, target))
  )
  denseEdges.push(makeEdge('node-01', 'node-03'), makeEdge('node-02', 'node-03'))
  const initialGraph = graphWithEdges(denseEdges)
  const [currentGraph, setCurrentGraph] = createSignal(initialGraph)
  MeasuredEdges.someCalls = 0
  MeasuredEdges.predicateCalls = 0
  MeasuredEdges.targetReads = 0

  render(() => (
    <KnowledgeGraphView
      graph={currentGraph()}
      graphLoading={false}
      graphAppendLoading={false}
      graphError=""
      evidence={[]}
      onSelectDocument={() => {}}
      graphFocused={false}
      graphEdgeKind="all"
      graphOrigin="all"
      graphCanGoBack={false}
      graphCanGoForward={false}
      graphMinConfidence={null}
    />
  ))

  await waitFor(() => expect(document.querySelectorAll('.graph-link')).toHaveLength(12))
  // The initial empty-node memo pass adds one extra scan before the visible-node pass and Set build.
  expectBoundedTargetReads(denseEdges.length, 3)
  expect(MeasuredEdges.someCalls).toBe(0)
  expect(MeasuredEdges.predicateCalls).toBe(0)

  MeasuredEdges.targetReads = 0
  fireEvent.input(screen.getByRole('searchbox', { name: 'Filter graph nodes' }), {
    target: { value: 'node 03' },
  })
  await waitFor(() => expect(document.querySelectorAll('.graph-link')).toHaveLength(1))
  expectBoundedTargetReads(denseEdges.length, 2)
  expect(MeasuredEdges.someCalls).toBe(0)

  const outgoingEdges = [makeEdge('node-03', 'node-07'), makeEdge('node-03', 'node-08')]
  MeasuredEdges.targetReads = 0
  setCurrentGraph(graphWithEdges(outgoingEdges))
  await waitFor(() => expect(document.querySelectorAll('.graph-link')).toHaveLength(0))
  expectBoundedTargetReads(outgoingEdges.length, 2)
  expect(MeasuredEdges.someCalls).toBe(0)

  const incomingEdges = [makeEdge('node-07', 'node-03'), makeEdge('node-08', 'node-03')]
  MeasuredEdges.targetReads = 0
  setCurrentGraph(graphWithEdges(incomingEdges))
  await waitFor(() => expect(document.querySelectorAll('.graph-link')).toHaveLength(1))
  expectBoundedTargetReads(incomingEdges.length, 2)
  expect(MeasuredEdges.someCalls).toBe(0)
})

test('filters retrieved evidence when graph data is unavailable', async () => {
  const evidence = ['Alpha notes', 'Beta report'].map((title, index) => ({
    chunk_id: `evidence-${index}`,
    source: index === 0 ? 'docs' : 'email',
    source_id: `source-${index}`,
    title,
    uri: null,
    content: '',
    score: 1,
    semantic_rank: null,
    lexical_rank: null,
    updated_at: '',
  }))
  const selectEvidence = spyOn({ select: (_id: string) => {} }, 'select')
  render(() => (
    <KnowledgeGraphView
      graph={null}
      graphLoading={false}
      graphAppendLoading={false}
      graphError="Graph unavailable"
      evidence={evidence}
      onSelect={selectEvidence}
      onSelectDocument={() => {}}
      graphFocused={false}
      graphEdgeKind="all"
      graphOrigin="all"
      graphCanGoBack={false}
      graphCanGoForward={false}
      graphMinConfidence={null}
    />
  ))
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Open evidence: Alpha notes' })).toBeTruthy()
  )
  expect(screen.getByRole('button', { name: 'Open evidence: Beta report' })).toBeTruthy()
  fireEvent.click(screen.getByRole('button', { name: 'Open evidence: Alpha notes' }))
  expect(selectEvidence).toHaveBeenCalledWith('evidence-0')
  const input = screen.getByRole('searchbox', { name: 'Filter graph nodes' })
  input.focus()
  fireEvent.input(input, { target: { value: 'ALPHA' } })
  await waitFor(() =>
    expect(screen.queryByRole('button', { name: 'Open evidence: Beta report' })).toBeNull()
  )
  expect(screen.getByRole('button', { name: 'Open evidence: Alpha notes' })).toBeTruthy()
  fireEvent.input(input, { target: { value: 'no such evidence' } })
  await waitFor(() =>
    expect(screen.queryByRole('button', { name: 'Open evidence: Alpha notes' })).toBeNull()
  )
  expect(screen.getByRole('searchbox', { name: 'Filter graph nodes' })).toBe(input)
  expect(document.activeElement).toBe(input)
  fireEvent.input(input, { target: { value: 'email' } })
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Open evidence: Beta report' })).toBeTruthy()
  )
  fireEvent.input(input, { target: { value: '' } })
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Open evidence: Alpha notes' })).toBeTruthy()
  )
})
