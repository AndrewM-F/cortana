import { expect, test } from 'bun:test'
import { mergeGraphPages } from './graphPages'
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
