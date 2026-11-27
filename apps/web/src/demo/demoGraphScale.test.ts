import { expect, test } from 'bun:test'

import { mergeGraphPages } from '../graphPages'
import { GRAPH_SCALE_NODE_COUNT, GRAPH_SCALE_PAGE_SIZE, graphScalePage } from './demoGraphScale'

test('graph scale demo pages exactly 10k unique nodes through cursors', () => {
  expect(GRAPH_SCALE_NODE_COUNT).toBe(10_000)
  const pages = []
  let cursor: string | undefined
  do {
    const page = graphScalePage(cursor)
    expect(page.nodes.length).toBeLessThanOrEqual(GRAPH_SCALE_PAGE_SIZE)
    pages.push(page)
    cursor = page.next_cursor ?? undefined
  } while (cursor)
  expect(pages).toHaveLength(GRAPH_SCALE_NODE_COUNT / GRAPH_SCALE_PAGE_SIZE)
  expect(pages[0]?.nodes.slice(0, 5).map((node) => node.kind)).toEqual([
    'workspace',
    'source',
    'source',
    'source',
    'source',
  ])

  const merged = mergeGraphPages(pages)
  expect(merged.nodes).toHaveLength(GRAPH_SCALE_NODE_COUNT)
  expect(new Set(merged.nodes.map((node) => node.id)).size).toBe(GRAPH_SCALE_NODE_COUNT)
  expect(merged.next_cursor).toBeNull()
  // Every edge points at nodes the merged pages contain.
  const ids = new Set(merged.nodes.map((node) => node.id))
  expect(merged.edges.every((edge) => ids.has(edge.source) && ids.has(edge.target))).toBe(true)
  expect(merged.edges.some((edge) => edge.kind === 'references')).toBe(true)
})

test('graph scale demo rejects malformed cursors', () => {
  expect(() => graphScalePage('graph-scale:0')).toThrow('malformed')
  expect(() => graphScalePage('large-demo:50')).toThrow('malformed')
  expect(() => graphScalePage(`graph-scale:${GRAPH_SCALE_NODE_COUNT}`)).toThrow('malformed')
})
