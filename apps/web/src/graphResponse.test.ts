import { expect, test } from 'bun:test'
import { parseBrainGraphPage } from './graphResponse'

function page(derivation?: unknown) {
  return {
    nodes: [],
    edges: [],
    next_cursor: null,
    ...(derivation === undefined ? {} : { derivation }),
  }
}

test('accepts enabled edge kinds from graph derivation metadata', () => {
  const parsed = parseBrainGraphPage(
    page({ enabled_edge_kinds: ['imports', 'semantically-related'] })
  )

  expect(parsed.derivation?.enabled_edge_kinds).toEqual(['imports', 'semantically-related'])
})

test('accepts an empty enabled edge-kind list and older responses without derivation', () => {
  expect(
    parseBrainGraphPage(page({ enabled_edge_kinds: [] })).derivation?.enabled_edge_kinds
  ).toEqual([])
  expect(parseBrainGraphPage(page()).derivation).toBeUndefined()
})

test('rejects malformed, duplicate, and unknown enabled edge kinds', () => {
  for (const derivation of [
    null,
    [],
    {},
    { enabled_edge_kinds: 'imports' },
    { enabled_edge_kinds: ['imports', 'imports'] },
    { enabled_edge_kinds: ['future-kind'] },
  ]) {
    expect(() => parseBrainGraphPage(page(derivation))).toThrow('Graph response was malformed')
  }
})
