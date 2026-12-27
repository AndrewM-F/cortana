import { isActionDisabled } from '../test/actionState'
import { afterEach, expect, spyOn, test } from 'bun:test'
import { createSignal, flush } from 'solid-js'
import { cleanup, fireEvent, render, screen, waitFor } from '../test/render'
import { act } from '../test/act'
import { Workspace, type WorkspaceTab } from './Workspace'
import { safeSourceLink } from '../sourceLinks'
import { answerResponse, canonicalDocument } from '../test/fixtures'
import type { AnswerResponse, BrainDocument } from '../types'
afterEach(cleanup)
/** Let every pending copy settle before asserting that nothing was shown. */
const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)))

test('document copy feedback follows the latest request and selected document', async () => {
  const original = Object.getOwnPropertyDescriptor(navigator, 'clipboard')
  const requests: { resolve(): void; reject(error: Error): void }[] = []
  Object.defineProperty(navigator, 'clipboard', {
    configurable: true,
    value: {
      writeText: () => new Promise<void>((resolve, reject) => requests.push({ resolve, reject })),
    },
  })
  try {
    const [selected, setSelected] = createSignal<BrainDocument>(canonicalDocument)
    render(() => <Workspace {...props} document={selected()} />)
    fireEvent.click(await screen.findByRole('button', { name: 'Copy content' }))
    fireEvent.click(screen.getByRole('button', { name: 'Copy citation' }))
    await act(() => requests[1]!.resolve())
    await waitFor(() => expect(screen.getByText('Citation copied.')).toBeTruthy())
    await act(() => requests[0]!.reject(new Error('old failure')))
    await settle()
    expect(screen.getByText('Citation copied.')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Copy content' }))
    setSelected({ ...canonicalDocument, id: 'other-document', title: 'Other document' })
    flush()
    await act(() => requests[2]!.resolve())
    await settle()
    expect(screen.queryByText('Canonical content copied.')).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Copy content' }))
    setSelected({
      ...canonicalDocument,
      id: 'other-document',
      title: 'Other document',
      content: 'Updated content',
    })
    flush()
    await act(() => requests[3]!.resolve())
    await settle()
    expect(screen.queryByText('Canonical content copied.')).toBeNull()
  } finally {
    if (original) Object.defineProperty(navigator, 'clipboard', original)
    else Reflect.deleteProperty(navigator, 'clipboard')
  }
})
const props = {
  query: 'release',
  answer: null,
  reflection: null,
  evidence: [],
  selected: 0,
  loading: false,
  error: '',
  document: null,
  documentLoading: false,
  graph: null,
  graphLoading: false,
  graphError: '',
  tab: 'document' as const,
  onTabChange: () => {},
  onSelect: () => {},
  onSelectDocument: () => {},
  onRetry: () => {},
}
test('source links reject executable and credential-bearing URLs', () => {
  expect(safeSourceLink('javascript:alert(1)')).toBeNull()
  expect(safeSourceLink('https://user:secret@example.test/private')).toBeNull()
  expect(safeSourceLink('file://remote.example/private.txt')).toBeNull()
  expect(safeSourceLink('file:///tmp/note.md')).toBeNull()
  expect(
    safeSourceLink('file:///tmp/note.md', {
      allowLocalFile: true,
    })
  ).toBe('file:///tmp/note.md')
  expect(safeSourceLink('slack://channel?team=&id=C123ABC&message=1712345678.000100')).toBe(
    'slack://channel?team=&id=C123ABC&message=1712345678.000100'
  )
  expect(safeSourceLink('slack://channel?id=C123ABC')).toBeNull()
  expect(safeSourceLink('slack://channel?id=C123ABC&message=1&message=2')).toBeNull()
  expect(
    safeSourceLink('slack://channel?id=C123ABC&message=1&redirect=https://evil.test')
  ).toBeNull()
  expect(safeSourceLink('notes://showNote?identifier=x-coredata%3A%2F%2Fnote-1')).toBe(
    'notes://showNote?identifier=x-coredata%3A%2F%2Fnote-1'
  )
  expect(safeSourceLink('notes://showNote?identifier=')).toBeNull()
  expect(safeSourceLink('notes://showNote?identifier=note-1&extra=1')).toBeNull()
  expect(safeSourceLink('buzz://persona/npub123/session%3A1')).toBe(
    'buzz://persona/npub123/session%3A1'
  )
  expect(safeSourceLink('buzz://persona/npub123/session/extra')).toBeNull()
  expect(safeSourceLink('buzz://persona/npub123/')).toBeNull()
  expect(safeSourceLink('buzz://persona/npub%2F123/session')).toBeNull()
  expect(safeSourceLink('buzz://persona/npub123/session?')).toBeNull()
  expect(safeSourceLink('https://example.test/releases')).toBe('https://example.test/releases')
})
test('unsafe document links are not rendered into the web shell', async () => {
  const unsafe = {
    ...canonicalDocument,
    uri: 'javascript:alert(1)',
  }
  render(() => <Workspace {...props} document={unsafe} />)
  expect(
    await screen.findByRole('heading', {
      name: unsafe.title,
    })
  ).toBeTruthy()
  expect(
    screen.queryByRole('link', {
      name: 'Open original source',
    })
  ).toBeNull()
  expect(
    screen.getByRole('button', {
      name: 'Copy content',
    })
  ).toBeTruthy()
  expect(
    screen.getByRole('button', {
      name: 'Copy citation',
    })
  ).toBeTruthy()
})
test('shadcn renderer composes workspace navigation and empty states from shared primitives', () => {
  render(() => <Workspace {...props} />)
  expect(document.querySelector('[data-m7-knowledge-workspace]')).toBeTruthy()
  // The shared Tabs carries no data-slot; the tablist/tab roles are its hook.
  expect(document.querySelector('[role="tablist"]')).toBeTruthy()
  expect(document.querySelector('[role="tab"]')).toBeTruthy()
  expect(document.querySelector('[data-slot="empty"]')).toBeTruthy()
  expect(screen.getByText('Choose a document')).toBeTruthy()
})
test('an explicit graph tab survives mounting with preloaded answer and document data', async () => {
  const tabChanges: string[] = []
  render(() => (
    <Workspace
      {...props}
      tab="graph"
      answer={{
        query: 'release',
        answer: 'Release details',
        evidence: [],
        mode: 'synthesized',
        cached: false,
        latency_ms: 10,
        warnings: [],
        plan: { queries: ['release'], model_generated: false },
      }}
      document={canonicalDocument}
      onTabChange={(tab) => tabChanges.push(tab)}
    />
  ))

  expect(tabChanges).toEqual([])
  // The strip stays mounted behind the graph, hidden.
  expect(screen.queryByRole('tablist')).toBeNull()
  expect(document.querySelector('[role="tablist"]')?.closest('[hidden]')).toBeTruthy()
  await waitFor(() => expect(screen.getByRole('heading', { name: 'Graph' })).toBeTruthy())
  expect(tabChanges).toEqual([])
})

test('leaving the graph shows the strip it kept, on the tab chosen before', async () => {
  const [tab, setTab] = createSignal<WorkspaceTab>('document')
  const tabChanges: string[] = []
  render(() => (
    <Workspace
      {...props}
      tab={tab()}
      document={canonicalDocument}
      onTabChange={(next) => {
        tabChanges.push(next)
        setTab(next)
        flush()
      }}
    />
  ))
  const strip = screen.getByRole('tablist')
  setTab('graph')
  flush()
  expect(screen.queryByRole('tablist')).toBeNull()
  setTab('document')
  flush()
  expect(screen.getByRole('tablist')).toBe(strip)
  expect(screen.getByRole('tab', { name: /Document/ }).getAttribute('aria-selected')).toBe('true')
  expect(tabChanges).toEqual([])
})
test('new answer and document data select their respective views after mount', async () => {
  const answerChanges: string[] = []
  const [answer, setAnswer] = createSignal<AnswerResponse | null>(null)
  render(() => (
    <Workspace
      {...props}
      tab="graph"
      answer={answer()}
      onTabChange={(tab) => answerChanges.push(tab)}
    />
  ))
  setAnswer({
    query: 'release',
    answer: 'Release details',
    evidence: [],
    mode: 'synthesized',
    cached: false,
    latency_ms: 10,
    warnings: [],
    plan: { queries: ['release'], model_generated: false },
  })
  flush()
  await waitFor(() => expect(answerChanges).toEqual(['answer']))

  cleanup()
  const documentChanges: string[] = []
  const [selectedDocument, setSelectedDocument] = createSignal<BrainDocument | null>(null)
  render(() => (
    <Workspace
      {...props}
      tab="graph"
      document={selectedDocument()}
      onTabChange={(tab) => documentChanges.push(tab)}
    />
  ))
  setSelectedDocument(canonicalDocument)
  flush()
  await waitFor(() => expect(documentChanges).toEqual(['document']))
})
test('refreshing a document keeps the current tab while a different document opens', async () => {
  const changes: string[] = []
  const [document, setDocument] = createSignal<BrainDocument | null>(canonicalDocument)
  render(() => (
    <Workspace
      {...props}
      tab="answer"
      answer={answerResponse}
      document={document()}
      onTabChange={(tab) => changes.push(tab)}
    />
  ))
  setDocument({ ...canonicalDocument, content: 'Refreshed content' })
  flush()
  await Promise.resolve()
  expect(changes).toEqual([])
  setDocument({ ...canonicalDocument, id: 'another-document' })
  flush()
  await waitFor(() => expect(changes).toEqual(['document']))
})
test('shows a search error while opening a document without duplicating the message', async () => {
  const [loadingDocument, setLoadingDocument] = createSignal(true)
  const [tab, setTab] = createSignal<'document' | 'graph'>('document')
  let retries = 0
  render(() => (
    <Workspace
      {...props}
      document={null}
      tab={tab()}
      documentLoading={loadingDocument()}
      error="Search unavailable"
      onRetry={() => {
        retries += 1
      }}
    />
  ))
  expect(screen.getByText('Opening document')).toBeTruthy()
  expect(screen.getAllByText(/^Search unavailable/)).toHaveLength(1)
  expect(
    screen.getByText(/^Search unavailable/).closest('[role="status"], [role="alert"]')
  ).toBeTruthy()
  fireEvent.click(screen.getByRole('button', { name: 'Try again' }))
  expect(retries).toBe(1)
  setLoadingDocument(false)
  flush()
  await waitFor(() => expect(screen.getAllByText(/^Search unavailable/)).toHaveLength(1))
  expect(
    screen.getByText(/^Search unavailable/).closest('[role="status"], [role="alert"]')
  ).toBeTruthy()
  setTab('graph')
  flush()
  await waitFor(() => expect(screen.getAllByText(/^Search unavailable/)).toHaveLength(1))
  expect(
    screen.getByText(/^Search unavailable/).closest('[role="status"], [role="alert"]')
  ).toBeTruthy()
})
test('shadcn workspace names revoked, loading, and malformed-content states without widening scope', async () => {
  let retries = 0
  render(() => (
    <Workspace
      {...props}
      error="Workspace access revoked"
      onRetry={() => {
        retries += 1
      }}
    />
  ))
  expect(screen.getByText(/Workspace access revoked/)).toBeTruthy()
  const retry = screen.getByRole('button', {
    name: 'Try again',
  })
  expect(retry.getAttribute('type')).toBe('button')
  fireEvent.click(retry)
  expect(retries).toBe(1)
  cleanup()
  render(() => <Workspace {...props} tab="answer" loading />)
  expect(screen.getByText('Searching your brain')).toBeTruthy()
  cleanup()
  const malformed = {
    ...canonicalDocument,
    content: '<script>window.location="https://example.test"</script>',
  }
  render(() => <Workspace {...props} document={malformed} />)
  expect(await screen.findByText(malformed.content)).toBeTruthy()
  expect(document.querySelector('.canonical-content script')).toBeNull()
})

function expectNoSplit(content: string, refresh: () => void) {
  let splits = 0
  const original = String.prototype.split
  const spy = spyOn(String.prototype, 'split').mockImplementation(function (this: string, ...args) {
    if (String(this) === content) splits++
    return Reflect.apply(original, this, args)
  })
  try {
    refresh()
    flush()
  } finally {
    spy.mockRestore()
  }
  expect(splits).toBe(0)
}

test('only the first 24 metadata fields are read, in display order, and refresh with the document', async () => {
  const metadata = Object.fromEntries(Array.from({ length: 24 }, (_, i) => [`key-${i}`, i]))
  let extraReads = 0
  Object.defineProperty(metadata, 'extra', {
    enumerable: true,
    get() {
      extraReads++
      return 'outside the preview'
    },
  })
  const [current, setCurrent] = createSignal<BrainDocument>({ ...canonicalDocument, metadata })
  render(() => <Workspace {...props} document={current()} />)
  fireEvent.click(await screen.findByRole('button', { name: 'Metadata (24)' }))
  await screen.findByText('key-23')
  expect(
    Array.from(document.querySelectorAll('.document-metadata dt'), (node) => node.textContent)
  ).toEqual(Object.keys(metadata).slice(0, 24))
  expect(extraReads).toBe(0)
  setCurrent({ ...canonicalDocument, metadata: { updated: ['new'] } })
  flush()
  expect(await screen.findByText('["new"]')).toBeTruthy()
  expect(screen.queryByText('key-23')).toBeNull()
})

for (const tab of ['answer', 'sources'] as const) {
  test(`${tab} keeps unchanged paragraphs across refreshes and renders revised text`, async () => {
    const content = 'Opening line\n\n\nSecond line'
    const [text, setText] = createSignal(content)
    const [version, setVersion] = createSignal(1)
    render(() => (
      <Workspace
        {...props}
        tab={tab}
        evidence={[
          {
            ...answerResponse.evidence[0],
            title: `Version ${version()}`,
            content: tab === 'sources' ? text() : 'Supporting excerpt',
          },
        ]}
        answer={{ ...answerResponse, latency_ms: version(), cached: false, answer: text() }}
      />
    ))
    await screen.findByText('Second line')
    expectNoSplit(content, () => setVersion(2))
    if (tab === 'answer') expect(screen.getByText('2 ms')).toBeTruthy()
    else expect(screen.getByRole('heading', { name: 'Version 2' })).toBeTruthy()
    setText('مرحبا')
    flush()
    expect(screen.getByText('مرحبا').getAttribute('dir')).toBe('auto')
    expect(screen.queryByText('Second line')).toBeNull()
  })
}

test('refreshing document metadata leaves unchanged text intact until the content changes', async () => {
  const content = 'Opening paragraph\n\nClosing paragraph'
  const [current, setCurrent] = createSignal({ ...canonicalDocument, content })
  render(() => <Workspace {...props} document={current()} />)
  await screen.findByText('Opening paragraph')
  expectNoSplit(content, () => setCurrent({ ...current(), title: 'Edited title' }))
  expect(screen.getByRole('heading', { name: 'Edited title' })).toBeTruthy()
  expect(screen.getByText('Closing paragraph')).toBeTruthy()
  setCurrent({ ...current(), content: 'Revised paragraph' })
  flush()
  expect(screen.getByText('Revised paragraph')).toBeTruthy()
  expect(screen.queryByText('Closing paragraph')).toBeNull()
})

test('switching evidence reuses paragraph elements and updates repeated and shorter text', async () => {
  const [selected, setSelected] = createSignal(0)
  const evidence = [
    {
      ...answerResponse.evidence[0],
      title: 'Passage 1',
      content: 'First step\n\nNext step\n\nSummary',
    },
    { ...answerResponse.evidence[1], title: 'Passage 2', content: 'שלום\n\nשלום' },
    { ...answerResponse.evidence[2], title: 'Passage 3', content: 'Done' },
  ]
  render(() => (
    <Workspace
      {...props}
      tab="sources"
      evidence={evidence}
      selected={selected()}
      onSelect={setSelected}
    />
  ))
  const first = await screen.findByText('First step')
  for (const index of [1, 2, 0]) {
    fireEvent.click(screen.getByRole('button', { name: new RegExp(evidence[index].title) }))
    await screen.findByRole('heading', { name: evidence[index].title })
    const paragraphs = document.querySelectorAll('#passage [dir="auto"]')
    expect(Array.from(paragraphs, (node) => node.textContent)).toEqual(
      evidence[index].content.split('\n\n')
    )
    expect(paragraphs[0] === first).toBe(true)
  }
})

test('unsafe retrieved-evidence links are not rendered into the web shell', async () => {
  render(() => (
    <Workspace
      {...props}
      document={null}
      tab="sources"
      evidence={[
        {
          chunk_id: 'unsafe-evidence',
          source: 'notes',
          source_id: 'note-1',
          title: 'Unsafe evidence',
          uri: 'javascript:alert(1)',
          content: 'Evidence excerpt',
          score: 0.9,
          semantic_rank: 1,
          lexical_rank: null,
          updated_at: '2026-01-01T00:00:00Z',
        },
      ]}
    />
  ))
  expect(
    await screen.findByRole('heading', {
      name: 'Unsafe evidence',
    })
  ).toBeTruthy()
  expect(
    screen.queryByRole('link', {
      name: 'Open original source',
    })
  ).toBeNull()
})
test('supported app source links keep an explicit open-source affordance', async () => {
  for (const uri of [
    'notes://showNote?identifier=x-coredata%3A%2F%2Fnote-1',
    'buzz://persona/npub123/session%3A1',
  ]) {
    cleanup()
    render(() => (
      <Workspace
        {...props}
        document={{
          ...canonicalDocument,
          uri,
        }}
      />
    ))
    const link = await screen.findByRole('link', {
      name: 'Open original source',
    })
    expect(link.getAttribute('href')).toBe(uri)
    expect(link.getAttribute('aria-label')).toBe('Open original source')
  }
})
test('graph failures expose a retry action', async () => {
  let retries = 0
  render(() => (
    <Workspace
      {...props}
      document={null}
      tab="graph"
      graphError="Graph data unavailable"
      onRetryGraph={() => {
        retries += 1
      }}
    />
  ))
  await waitFor(() => expect(screen.queryByText('Loading knowledge graph')).toBeNull())
  expect(
    screen.getByRole('heading', {
      name: 'Graph unavailable',
    })
  ).toBeTruthy()
  expect(
    screen.getByRole('button', {
      name: 'Try again',
    }).className
  ).toContain('bg-primary')
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Try again',
    })
  )
  expect(retries).toBe(1)
})
test('graph retries stay outside the live summary and document nodes describe their destination', async () => {
  render(() => (
    <Workspace
      {...props}
      document={null}
      tab="graph"
      graph={{
        nodes: [
          {
            id: 'document:one',
            kind: 'document',
            label: 'A very long document title that remains readable when the graph card is narrow',
            project: 'work',
            source: 'notes',
            document_id: 'one',
          },
        ],
        edges: [
          {
            source: 'source:notes',
            target: 'document:one',
            kind: 'contains',
          },
        ],
        next_cursor: null,
      }}
      graphError="Graph data unavailable"
      onRetryGraph={() => {}}
      onSelectDocument={() => {}}
    />
  ))
  await waitFor(() => expect(screen.queryByText('Loading knowledge graph')).toBeNull())
  const summary = screen.getByRole('status')
  expect(summary.querySelector('button')).toBeNull()
  expect(
    screen.getByRole('button', {
      name: 'Retry graph',
    })
  ).toBeTruthy()
  expect(
    screen.getByRole('button', {
      name: /Open document:/,
    })
  ).toBeTruthy()
  expect(
    screen
      .getByRole('button', {
        name: /Open document:/,
      })
      .getAttribute('aria-label')
  ).toContain('Open document')
  expect(document.querySelector('.graph-links line')).toBeTruthy()
})
test('graph exposes bounded pagination when another page is available', async () => {
  let loads = 0
  render(() => (
    <Workspace
      {...props}
      document={null}
      tab="graph"
      graph={{
        nodes: Array.from(
          {
            length: 13,
          },
          (_, index) => ({
            id: `document:${index}`,
            kind: 'document' as const,
            label: `Document ${index}`,
            project: 'work',
            source: 'notes',
            document_id: String(index),
          })
        ),
        edges: [],
        next_cursor: 'next-page',
      }}
      onLoadMoreGraph={() => {
        loads += 1
      }}
      onSelectDocument={() => {}}
    />
  ))
  await waitFor(() => expect(screen.queryByText('Loading knowledge graph')).toBeNull())
  expect(screen.getByText('Showing 12 of 13 documents · 0 links')).toBeTruthy()
  const loadMore = screen.getByRole('button', {
    name: 'Load more nodes',
  })
  expect(loadMore.className).toContain('bg-secondary')
  fireEvent.click(loadMore)
  expect(loads).toBe(1)
})
test('an empty graph page does not reuse unrelated retrieved evidence', async () => {
  render(() => (
    <Workspace
      {...props}
      document={null}
      tab="graph"
      evidence={[
        {
          chunk_id: 'stale-evidence',
          source: 'notes',
          source_id: 'note-1',
          title: 'Stale filtered result',
          uri: null,
          content: 'This result belongs to a previous query.',
          score: 0.8,
          semantic_rank: 1,
          lexical_rank: null,
          updated_at: '2026-01-01T00:00:00Z',
        },
      ]}
      graph={{
        nodes: [],
        edges: [],
        next_cursor: null,
      }}
    />
  ))
  await waitFor(() => expect(screen.queryByText('Loading knowledge graph')).toBeNull())
  expect(
    screen.getByRole('heading', {
      name: 'No graph data',
    })
  ).toBeTruthy()
  expect(
    screen.queryByRole('button', {
      name: /Stale filtered result/,
    })
  ).toBeNull()
})
test('graph supports bounded filtering and explains selected relationships', async () => {
  const focused: string[] = []
  const relationshipFilters: string[] = []
  render(() => (
    <Workspace
      {...props}
      document={null}
      tab="graph"
      graph={{
        nodes: [
          {
            id: 'document:one',
            kind: 'document',
            label: 'Release notes',
            project: 'work',
            source: 'code',
            document_id: 'one',
          },
          {
            id: 'document:two',
            kind: 'document',
            label: 'Personal journal',
            project: 'personal',
            source: 'notes',
            document_id: 'two',
          },
        ],
        edges: [
          {
            source: 'source:code',
            target: 'document:one',
            kind: 'contains',
            origin: 'explicit',
            citation_authority: true,
            support: {
              record_ids: ['one'],
              invalidation_keys: ['document:one@sha256:abc'],
            },
          },
        ],
        next_cursor: null,
      }}
      onSelectDocument={() => {}}
      onFocusGraphNode={(node) => focused.push(node.id)}
      onGraphEdgeKindChange={(kind) => relationshipFilters.push(kind)}
      onGraphOriginChange={(origin) => relationshipFilters.push(origin)}
      onGraphMinConfidenceChange={(confidence) => relationshipFilters.push(String(confidence))}
    />
  ))
  await waitFor(() => expect(screen.queryByText('Loading knowledge graph')).toBeNull())
  const filter = screen.getByRole('searchbox', {
    name: 'Filter graph nodes',
  })
  fireEvent.input(filter, {
    target: {
      value: 'release',
    },
  })
  expect(
    screen.getByRole('button', {
      name: /Open document: Release notes/,
    })
  ).toBeTruthy()
  expect(
    screen.queryByRole('button', {
      name: /Open document: Personal journal/,
    })
  ).toBeNull()
  fireEvent.click(
    screen.getByRole('button', {
      name: /Open document: Release notes/,
    })
  )
  expect(
    screen.getByRole('complementary', {
      name: 'Selected graph node',
    })
  ).toBeTruthy()
  expect(screen.getByText('Contained by its workspace or source')).toBeTruthy()
  expect(
    screen.getByText('Explicit relationship · 1 supporting record · citation-capable')
  ).toBeTruthy()
  expect(
    screen.getByRole('button', {
      name: 'Open document',
    })
  ).toBeTruthy()
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Expand one-hop relationships',
    })
  )
  expect(focused).toEqual(['document:one'])
  fireEvent.change(
    screen.getByRole('combobox', {
      name: 'Filter graph relationships',
    }),
    {
      target: {
        value: 'contains',
      },
    }
  )
  fireEvent.change(
    screen.getByRole('combobox', {
      name: 'Filter graph relationship origin',
    }),
    {
      target: {
        value: 'explicit',
      },
    }
  )
  fireEvent.change(
    screen.getByRole('combobox', {
      name: 'Filter graph minimum confidence',
    }),
    {
      target: {
        value: '0.75',
      },
    }
  )
  expect(relationshipFilters).toEqual(['contains', 'explicit', '0.75'])
}, 15_000)
test('graph keeps the selection across reordered revalidations and prunes vanished nodes', async () => {
  const firstPage = {
    nodes: [
      {
        id: 'document:one',
        kind: 'document' as const,
        label: 'Release notes',
        project: 'work',
        source: 'code',
        document_id: 'one',
      },
      {
        id: 'document:two',
        kind: 'document' as const,
        label: 'Personal journal',
        project: 'personal',
        source: 'notes',
        document_id: 'two',
      },
    ],
    edges: [],
    next_cursor: null,
  }
  const [graph, setGraph] = createSignal(firstPage)
  render(() => (
    <Workspace {...props} document={null} tab="graph" graph={graph()} onSelectDocument={() => {}} />
  ))
  await waitFor(() => expect(screen.queryByText('Loading knowledge graph')).toBeNull())
  fireEvent.click(
    screen.getByRole('button', {
      name: /Open document: Release notes/,
    })
  )
  expect(
    screen.getByRole('complementary', {
      name: 'Selected graph node',
    })
  ).toBeTruthy()
  // A silent revalidation that returns the same nodes in a different order
  // must not clear the selection or hide the inspector.
  setGraph({
    nodes: firstPage.nodes.toReversed(),
    edges: [],
    next_cursor: null,
  })
  flush()
  expect(
    screen.getByRole('complementary', {
      name: 'Selected graph node',
    })
  ).toBeTruthy()
  expect(
    screen.getByRole('button', {
      name: 'Open document',
    })
  ).toBeTruthy()
  setGraph({ nodes: [firstPage.nodes[1]], edges: [], next_cursor: null })
  flush()
  expect(
    screen.queryByRole('complementary', {
      name: 'Selected graph node',
    })
  ).toBeNull()
})
test('graph exposes workspace and source nodes with bounded type filters', async () => {
  const focused: string[] = []
  render(() => (
    <Workspace
      {...props}
      document={null}
      tab="graph"
      graph={{
        nodes: [
          {
            id: 'workspace:work',
            kind: 'workspace',
            label: 'work',
            project: 'work',
            source: null,
            document_id: null,
          },
          {
            id: 'source:work:notes',
            kind: 'source',
            label: 'notes',
            project: 'work',
            source: 'notes',
            document_id: null,
          },
          {
            id: 'document:one',
            kind: 'document',
            label: 'Release notes',
            project: 'work',
            source: 'notes',
            document_id: 'one',
          },
        ],
        edges: [
          {
            source: 'workspace:work',
            target: 'source:work:notes',
            kind: 'contains',
          },
          {
            source: 'source:work:notes',
            target: 'document:one',
            kind: 'contains',
          },
        ],
        next_cursor: null,
      }}
      onFocusGraphNode={(node) => focused.push(`${node.kind}:${node.project}:${node.source ?? ''}`)}
    />
  ))
  await waitFor(() => expect(screen.queryByText('Loading knowledge graph')).toBeNull())
  expect(
    screen.getByRole('button', {
      name: 'Focus workspace: work',
    })
  ).toBeTruthy()
  expect(
    screen.getByRole('button', {
      name: 'Focus source: notes',
    })
  ).toBeTruthy()
  expect(
    screen.getByRole('button', {
      name: 'Open document: Release notes',
    })
  ).toBeTruthy()
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Focus workspace: work',
    })
  )
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Focus source: notes',
    })
  )
  expect(focused).toEqual(['workspace:work:', 'source:work:notes'])
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Sources',
    })
  )
  expect(
    screen.getByRole('button', {
      name: 'Focus source: notes',
    })
  ).toBeTruthy()
  expect(
    screen.queryByRole('button', {
      name: 'Focus workspace: work',
    })
  ).toBeNull()
  expect(
    screen.queryByRole('button', {
      name: 'Open document: Release notes',
    })
  ).toBeNull()
  expect(screen.getByText('Showing 1 of 1 node · 2 links')).toBeTruthy()
})
test('a graph filter with no matches keeps the toolbar so the filter can be edited or cleared', async () => {
  render(() => (
    <Workspace
      {...props}
      document={null}
      tab="graph"
      graph={{
        nodes: [
          {
            id: 'document:one',
            kind: 'document',
            label: 'Release notes',
            project: 'work',
            source: 'code',
            document_id: 'one',
          },
        ],
        edges: [],
        next_cursor: null,
      }}
    />
  ))
  await waitFor(() => expect(screen.queryByText('Loading knowledge graph')).toBeNull())
  const filter = screen.getByRole('searchbox', { name: 'Filter graph nodes' }) as HTMLInputElement
  fireEvent.input(filter, { target: { value: 'zzz' } })
  expect(screen.getByText('No matching graph nodes')).toBeTruthy()
  // The field survives the empty result: same element, still typed into.
  expect(screen.getByRole('searchbox', { name: 'Filter graph nodes' })).toBe(filter)
  expect(filter.value).toBe('zzz')
  expect(screen.getByRole('combobox', { name: 'Filter graph relationships' })).toBeTruthy()
  fireEvent.input(filter, { target: { value: 'release' } })
  expect(screen.queryByText('No matching graph nodes')).toBeNull()
  expect(screen.getByRole('button', { name: /Open document: Release notes/ })).toBeTruthy()
  fireEvent.input(filter, { target: { value: 'zzz' } })
  fireEvent.click(screen.getByRole('button', { name: 'Clear filter' }))
  expect(screen.queryByText('No matching graph nodes')).toBeNull()
  expect(filter.value).toBe('')
  // Clearing must not remount the toolbar either.
  expect(screen.getByRole('searchbox', { name: 'Filter graph nodes' })).toBe(filter)
  expect(screen.getByRole('button', { name: /Open document: Release notes/ })).toBeTruthy()
})
test('a node type with no nodes keeps the type filter available instead of reporting no graph data', async () => {
  render(() => (
    <Workspace
      {...props}
      document={null}
      tab="graph"
      graph={{
        nodes: [
          {
            id: 'document:one',
            kind: 'document',
            label: 'Release notes',
            project: 'work',
            source: 'code',
            document_id: 'one',
          },
        ],
        edges: [],
        next_cursor: null,
      }}
    />
  ))
  await waitFor(() => expect(screen.queryByText('Loading knowledge graph')).toBeNull())
  fireEvent.click(screen.getByRole('button', { name: 'Workspaces' }))
  expect(screen.getByText('No matching graph nodes')).toBeTruthy()
  expect(screen.queryByText('No graph data')).toBeNull()
  fireEvent.click(screen.getByRole('button', { name: 'All' }))
  expect(screen.getByRole('button', { name: /Open document: Release notes/ })).toBeTruthy()
})
const evidenceItem = {
  chunk_id: 'release-notes',
  source: 'work-code',
  source_id: 'release-1',
  title: 'Release notes',
  uri: null,
  content: 'Evidence excerpt',
  score: 0.9,
  semantic_rank: 1,
  lexical_rank: null,
  updated_at: '2026-01-01T00:00:00Z',
}
test('document is the default primary view and result tabs stay hidden until a search returns evidence', () => {
  render(() => <Workspace {...props} />)
  expect(
    screen
      .getByRole('tab', {
        name: 'Document',
      })
      .getAttribute('aria-selected')
  ).toBe('true')
  expect(
    screen.getByRole('heading', {
      name: 'Choose a document',
    })
  ).toBeTruthy()
  for (const name of ['Answer', 'Evidence', 'Timeline']) {
    expect(
      screen.queryByRole('tab', {
        name,
      })
    ).toBeNull()
  }
  // Document remains first-class without a search result; Graph is a rail-only view.
  expect(
    isActionDisabled(
      screen.getByRole('tab', {
        name: 'Document',
      })
    )
  ).toBe(false)
})
test('result tabs cannot be activated before a search because they are hidden', () => {
  let changed = ''
  render(() => (
    <Workspace
      {...props}
      onTabChange={(next) => {
        changed = next
      }}
    />
  ))
  expect(
    screen.queryByRole('tab', {
      name: 'Answer',
    })
  ).toBeNull()
  expect(
    screen.queryByRole('tab', {
      name: 'Evidence',
    })
  ).toBeNull()
  expect(
    screen.queryByRole('tab', {
      name: 'Timeline',
    })
  ).toBeNull()
  expect(changed).toBe('')
})
test('answer, evidence, and timeline tabs enable once evidence arrives and keep direct result navigation', async () => {
  let changed = ''
  render(() => (
    <Workspace
      {...props}
      tab="answer"
      answer={null}
      evidence={[evidenceItem]}
      onTabChange={(next) => {
        changed = next
      }}
    />
  ))
  for (const name of ['Answer', 'Evidence', 'Timeline']) {
    expect(
      isActionDisabled(
        screen.getByRole('tab', {
          name: new RegExp(name),
        })
      )
    ).toBe(false)
  }
  expect(
    screen.getByRole('tab', {
      name: /Evidence/,
    }).textContent
  ).toContain('1')

  // Clicking a cited passage still routes straight to the Evidence tab.
  fireEvent.click(
    await screen.findByRole('button', {
      name: /Release notes/,
    })
  )
  expect(changed).toBe('sources')
})
test('workspace renders the shipped app icon asset with decorative alt/aria behavior', () => {
  render(() => (
    <Workspace
      {...props}
      tab="answer"
      answer={{
        query: 'release',
        answer: 'Evidence brief',
        evidence: [evidenceItem],
        plan: {
          queries: ['release'],
          model_generated: false,
        },
        mode: 'extractive',
        cached: false,
        latency_ms: 0,
        warnings: [],
      }}
      evidence={[evidenceItem]}
    />
  ))

  // The Answer tab uses the shipped asset as its product mark.
  const icons = Array.from(document.querySelectorAll<HTMLImageElement>('img[src="/app-icon.svg"]'))
  expect(icons.length).toBeGreaterThanOrEqual(1)
  for (const icon of icons) {
    expect(icon.getAttribute('alt')).toBe('')
    expect(icon.getAttribute('aria-hidden')).toBe('true')
  }
  expect(
    screen
      .getByRole('tab', {
        name: 'Answer',
      })
      .querySelector('img[src="/app-icon.svg"]')
  ).toBeTruthy()
  // No inline CortanaBrandMark markup remains anywhere in the workspace.
  expect(document.querySelector('svg[viewBox="0 0 1024 1024"]')).toBeNull()
})
test('answer notes use a shared Card summary and keep the memory block a labelled region', async () => {
  render(() => (
    <Workspace
      {...props}
      tab="answer"
      answer={{
        query: 'release',
        answer: 'Merge after checks.\n\nKeep a rollback owner.',
        evidence: [evidenceItem],
        mode: 'extractive',
        cached: false,
        latency_ms: 10,
        warnings: [],
        plan: { queries: ['release'], model_generated: false },
        memories: [
          {
            id: 'm1',
            kind: 'fact',
            project: 'work',
            title: 'Rollback owner',
            content: 'Sam owns rollback.',
            valid_until: '2026-09-01T00:00:00Z',
            confidence: 1,
            importance: 1,
            updated_at: '2026-07-01T00:00:00Z',
          },
          {
            id: 'm2',
            kind: 'fact',
            project: 'work',
            title: 'Release cadence',
            content: 'Minor releases ship weekly.',
            confidence: 1,
            importance: 1,
            updated_at: '2026-07-02T00:00:00Z',
          },
        ],
      }}
      evidence={[evidenceItem]}
    />
  ))
  const summary = (await screen.findByText('Merge after checks.')).closest('[data-slot="card"]')
  expect(summary).toBeTruthy()
  expect(summary?.querySelectorAll('p').length).toBe(2)
  const memory = screen.getByRole('region', { name: 'Native agent memory' })
  expect(memory.getAttribute('data-slot')).toBe('card')
  const entries = memory.querySelectorAll('article')
  expect(entries).toHaveLength(2)
  expect(entries[0].textContent).toContain(
    `fact · durable · workspace · work · confidence 1.00 · expires ${new Date('2026-09-01T00:00:00Z').toLocaleDateString()}`
  )
  expect(entries[1].textContent).toEndWith('fact · durable · workspace · work · confidence 1.00')
  // A configured model can fall back to extractive answers, so the note must not
  // imply that the model is unconfigured.
  expect(screen.getByText('Extracted from the cited passages.').textContent).not.toContain(
    'configured'
  )
  expect(document.querySelector('.answer-copy, .answer-memory, .answer-note')).toBeNull()
})
test('a reflection keeps its chronology and proposed memories as labelled Card regions', async () => {
  render(() => (
    <Workspace
      {...props}
      tab="answer"
      reflection={{
        contract_version: '1',
        request_digest: 'd',
        status: 'completed',
        objective: 'Release habits',
        memory_revision: 3,
        privacy_scope_digest: 'p',
        provider: { policy: 'deterministic-only', selected: 'deterministic', status: 'ok' },
        claims: [
          {
            text: 'Releases are weekly.',
            supporting_memory_ids: ['m1'],
            supporting_evidence_ids: [],
          },
        ],
        patterns: [],
        tensions: [],
        recommendations: [],
        chronology: [{ observed_at: '2026-07-01', title: 'First release', memory_id: 'm1' }],
        proposed_candidates: [
          {
            project: 'work',
            title: 'Weekly cadence',
            content: 'Ship weekly.',
            content_type: 'fact',
            retention_tier: 'durable',
            scope: 'project',
            supporting_memory_ids: ['m1'],
            approval_required: true,
          },
        ],
        derived_representations: [],
        memory_relations: [],
        evidence_ids: [],
        metrics: {
          memories_considered: 1,
          memories_included: 1,
          evidence_considered: 0,
          evidence_included: 0,
          estimated_tokens: 10,
          canonical_memory_mutated: false,
        },
      }}
    />
  ))
  for (const name of ['Reflection chronology', 'Review-only proposed memories']) {
    // The reflection view loads on demand, so wait for it.
    const region = await screen.findByRole('region', { name })
    expect(region.getAttribute('data-slot')).toBe('card')
  }
  expect(screen.getByText('Releases are weekly.').closest('[data-slot="card"]')).toBeTruthy()
  expect(document.querySelector('.answer-copy, .answer-memory, .answer-note')).toBeNull()
})

test('the Evidence and Timeline tabs say so when a result cites no passages', () => {
  const [tab, setTab] = createSignal<WorkspaceTab>('sources')
  render(() => (
    <Workspace
      {...props}
      answer={{ ...answerResponse, evidence: [] }}
      tab={tab()}
      onTabChange={setTab}
    />
  ))
  expect(screen.getByRole('heading', { name: 'No cited passages' })).toBeTruthy()
  setTab('timeline')
  flush()
  expect(screen.getByRole('heading', { name: 'No cited passages' })).toBeTruthy()
})

test('document and answer paragraphs take their direction from their own text', async () => {
  const { unmount } = render(() => (
    <Workspace {...props} document={{ ...canonicalDocument, content: 'ناقش الفريق الخطة.' }} />
  ))
  expect((await screen.findByText('ناقش الفريق الخطة.')).getAttribute('dir')).toBe('auto')
  unmount()
  render(() => (
    <Workspace {...props} answer={{ ...answerResponse, answer: 'הצוות דן בתקציב.' }} tab="answer" />
  ))
  expect((await screen.findByText('הצוות דן בתקציב.')).getAttribute('dir')).toBe('auto')
})
