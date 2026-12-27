import { expect, test } from 'bun:test'
import { appendGraphPage, mergeGraphPages } from './graphPages'
import type { BrainGraphPage } from './types'

const page = (
  edges: BrainGraphPage['edges'],
  next_cursor: string | null = null
): BrainGraphPage => ({
  nodes: [],
  edges,
  next_cursor,
})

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

test('merges repeated server edges by identity and keeps bounded support in first-seen order', () => {
  const merged = mergeGraphPages([
    page(
      [
        {
          source: 'workspace:personal',
          target: 'source:%5B%22personal%22%2C%22notes%22%5D',
          kind: 'contains',
          origin: 'explicit',
          updated_at: '2026-11-08T12:00:00Z',
          support: {
            record_ids: ['record-newer'],
            invalidation_keys: ['revision-newer'],
          },
        },
      ],
      'next-page'
    ),
    page([
      {
        source: 'workspace:personal',
        target: 'source:%5B%22personal%22%2C%22notes%22%5D',
        kind: 'contains',
        origin: 'explicit',
        updated_at: '2026-11-07T12:00:00Z',
        support: {
          record_ids: ['record-older', 'record-newer'],
          invalidation_keys: ['revision-older', 'revision-newer'],
        },
      },
    ]),
  ])

  expect(merged.edges).toHaveLength(1)
  expect(merged.edges[0]?.updated_at).toBe('2026-11-08T12:00:00Z')
  expect(merged.edges[0]?.support).toEqual({
    record_ids: ['record-newer', 'record-older'],
    invalidation_keys: ['revision-newer', 'revision-older'],
  })
  expect(merged.next_cursor).toBeNull()
})

test('keeps origin-distinct identities separate under the graph contract', () => {
  // Contract-only: current server producers assign one origin per edge kind,
  // but the response contract and server dedup key include origin. The v1
  // schema does not constrain origin by relationship kind.
  const merged = mergeGraphPages([
    page([
      {
        source: 'workspace:personal',
        target: 'source:%5B%22personal%22%2C%22notes%22%5D',
        kind: 'contains',
        origin: 'explicit',
        support: { record_ids: ['explicit-record'], invalidation_keys: ['explicit-key'] },
      },
    ]),
    page([
      {
        source: 'workspace:personal',
        target: 'source:%5B%22personal%22%2C%22notes%22%5D',
        kind: 'contains',
        origin: 'derived',
        support: { record_ids: ['derived-record'], invalidation_keys: ['derived-key'] },
      },
    ]),
  ])

  expect(merged.edges.map((edge) => edge.origin)).toEqual(['explicit', 'derived'])
})

test('caps merged support lists at the server contract bound', () => {
  const firstIds = Array.from({ length: 64 }, (_, index) => `record-${index}`)
  const merged = mergeGraphPages([
    page([
      {
        source: 'workspace:personal',
        target: 'source:notes',
        kind: 'contains',
        origin: 'explicit',
        support: {
          record_ids: firstIds,
          invalidation_keys: firstIds.map((id) => `key:${id}`),
        },
      },
    ]),
    page([
      {
        source: 'workspace:personal',
        target: 'source:notes',
        kind: 'contains',
        origin: 'explicit',
        support: { record_ids: ['overflow'], invalidation_keys: ['key:overflow'] },
      },
    ]),
  ])

  expect(merged.edges[0]?.support?.record_ids).toHaveLength(64)
  expect(merged.edges[0]?.support?.invalidation_keys).toHaveLength(64)
  expect(merged.edges[0]?.support?.record_ids).not.toContain('overflow')
})

test('preserves enabled edge-kind metadata from the first page, including an empty set', () => {
  const nextPage = page([])
  nextPage.derivation = graphDerivation(['calls'])

  const merged = mergeGraphPages([
    { ...page([]), derivation: graphDerivation(['imports']) },
    nextPage,
  ])
  expect(merged.derivation?.enabled_edge_kinds).toEqual(['imports'])

  const empty = mergeGraphPages([{ ...page([]), derivation: graphDerivation([]) }])
  expect(empty.derivation?.enabled_edge_kinds).toEqual([])
})

const containsEdge = (target: string, record: string): BrainGraphPage['edges'][number] => ({
  source: 'workspace:personal',
  target,
  kind: 'contains',
  origin: 'explicit',
  support: { record_ids: [record], invalidation_keys: [] },
})
const documentNode = (id: string): BrainGraphPage['nodes'][number] =>
  ({ id, kind: 'document', label: id }) as BrainGraphPage['nodes'][number]

test('appending pages one at a time matches merging every page at once', () => {
  const edge = containsEdge
  const node = documentNode
  const pages: BrainGraphPage[] = [
    { nodes: [node('a'), node('b')], edges: [edge('a', 'r1'), edge('b', 'r2')], next_cursor: 'p2' },
    { nodes: [node('b'), node('c')], edges: [edge('b', 'r3'), edge('c', 'r4')], next_cursor: 'p3' },
    { nodes: [node('c'), node('d')], edges: [edge('a', 'r5'), edge('d', 'r6')], next_cursor: null },
  ]
  let appended = mergeGraphPages([pages[0]!])
  const firstMerge = appended
  appended = appendGraphPage(appended, pages[1]!)
  appended = appendGraphPage(appended, pages[2]!)
  expect(appended).toEqual(mergeGraphPages(pages))
  expect(appended.nodes.map((item) => item.id)).toEqual(['a', 'b', 'c', 'd'])
  expect(appended.edges[0]?.support?.record_ids).toEqual(['r1', 'r5'])
  expect(appended.next_cursor).toBeNull()
  // The earlier merged page is left as it was, and appending to it again
  // rebuilds its index instead of reusing the one the later page took over.
  expect(firstMerge.nodes.map((item) => item.id)).toEqual(['a', 'b'])
  expect(appendGraphPage(firstMerge, pages[2]!)).toEqual(mergeGraphPages([pages[0]!, pages[2]!]))
})

test('refresh preserves first occurrences and supports independent appends without mutating inputs', () => {
  const first = {
    ...page([containsEdge('a', 'r1'), containsEdge('a', 'r2')], 'p2'),
    nodes: [documentNode('a'), { ...documentNode('a'), label: 'duplicate' }],
    corpus_revision: 7,
  }
  const second = { ...page([containsEdge('b', 'r3')], 'p3'), nodes: [documentNode('b')] }
  const pages = [first, second]
  const original = structuredClone(pages)
  const refreshed = mergeGraphPages(pages)
  expect(refreshed).toEqual({
    ...first,
    nodes: [documentNode('a'), documentNode('b')],
    edges: [
      { ...containsEdge('a', 'r1'), support: { record_ids: ['r1', 'r2'], invalidation_keys: [] } },
      containsEdge('b', 'r3'),
    ],
    next_cursor: 'p3',
  })
  const before = structuredClone(refreshed)
  for (const target of ['a', 'b']) {
    const next = page([containsEdge(target, 'r4')])
    expect(appendGraphPage(refreshed, next)).toEqual(mergeGraphPages([...pages, next]))
  }
  expect(refreshed).toEqual(before)
  expect(pages).toEqual(original)
})
