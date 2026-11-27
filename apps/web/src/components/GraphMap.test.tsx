import { afterEach, expect, spyOn, test } from 'bun:test'
import { cleanup, fireEvent, render, screen, waitFor } from '../test/render'

import GraphMap from './GraphMap'
import KnowledgeGraphView from './KnowledgeGraphView'
import type { BrainGraphNode, BrainGraphPage } from '../types'

afterEach(cleanup)

function documentNode(index: number): BrainGraphNode {
  return {
    id: `doc-${index}`,
    kind: 'document',
    label: `Document ${index}`,
    project: 'test',
    source: null,
    document_id: `document-${index}`,
  }
}

function pagedGraph(count: number, nextCursor: string | null = null): BrainGraphPage {
  return {
    nodes: Array.from({ length: count }, (_, index) => documentNode(index)),
    edges: Array.from({ length: count - 1 }, (_, index) => ({
      source: `doc-${Math.floor(index / 4)}`,
      target: `doc-${index + 1}`,
      kind: 'references' as const,
    })),
    next_cursor: nextCursor,
  }
}

const viewProps = {
  graphLoading: false,
  graphAppendLoading: false,
  graphError: '',
  evidence: [],
  onSelectDocument: () => {},
  graphFocused: false,
  graphEdgeKind: 'all',
  graphOrigin: 'all',
  graphCanGoBack: false,
  graphCanGoForward: false,
  graphMinConfidence: null,
} satisfies Omit<Parameters<typeof KnowledgeGraphView>[0], 'graph'>

function sizeCanvas(width: number, height: number) {
  return spyOn(HTMLCanvasElement.prototype, 'getBoundingClientRect').mockImplementation(
    () =>
      ({
        x: 0,
        y: 0,
        left: 0,
        top: 0,
        width,
        height,
        right: width,
        bottom: height,
        toJSON: () => ({}),
      }) as DOMRect
  )
}

test('map layout draws every loaded node instead of the bounded orbit window', async () => {
  render(() => (
    <KnowledgeGraphView {...viewProps} graph={pagedGraph(500, 'next')} onLoadMore={() => {}} />
  ))
  expect(screen.getByRole('button', { name: 'Open document: Document 0' })).toBeTruthy()
  expect(document.querySelector('canvas')).toBeNull()
  expect(
    screen.getByRole('button', { name: 'Map layout' }).querySelector('svg.lucide-network')
  ).toBeTruthy()

  fireEvent.click(screen.getByRole('button', { name: 'Map layout' }))
  await waitFor(() => expect(document.querySelector('canvas')).toBeTruthy())
  expect(document.querySelector('canvas')?.getAttribute('data-node-count')).toBe('500')
  expect(document.querySelector('canvas')?.getAttribute('aria-hidden')).toBe('true')
  expect(screen.queryByRole('button', { name: 'Open document: Document 0' })).toBeNull()
  expect(screen.getByRole('status').textContent).toContain('500 nodes · 499 links')
  // Server paging stays available; the local orbit window control does not apply.
  expect(screen.getByRole('button', { name: 'Load more nodes' })).toBeTruthy()
  expect(screen.queryByRole('button', { name: 'Show more nodes' })).toBeNull()
  for (const name of ['Zoom in', 'Zoom out', 'Fit graph']) {
    expect(screen.getByRole('button', { name })).toBeTruthy()
  }

  fireEvent.click(screen.getByRole('button', { name: 'Orbit layout' }))
  await waitFor(() => expect(document.querySelector('canvas')).toBeNull())
  expect(screen.getByRole('button', { name: 'Open document: Document 0' })).toBeTruthy()
})

test('map follows the text filter', async () => {
  render(() => <KnowledgeGraphView {...viewProps} graph={pagedGraph(40)} />)
  fireEvent.click(screen.getByRole('button', { name: 'Map layout' }))
  fireEvent.input(screen.getByRole('searchbox', { name: 'Filter graph nodes' }), {
    target: { value: 'Document 3' },
  })
  // Document 3 and Document 30-39.
  await waitFor(() =>
    expect(document.querySelector('canvas')?.getAttribute('data-node-count')).toBe('11')
  )
})

test('a click on a node selects it and a drag pans instead', async () => {
  const rect = sizeCanvas(400, 300)
  try {
    const selected: string[] = []
    render(() => (
      <GraphMap
        nodes={[documentNode(1)]}
        edges={[]}
        selectedId={null}
        onSelect={(node) => selected.push(node.id)}
      />
    ))
    const canvas = document.querySelector('canvas')!
    // The view fits the single node into the middle of the canvas.
    await waitFor(() => expect(canvas.width).toBeGreaterThan(0))
    fireEvent.pointerDown(canvas, { pointerId: 1, clientX: 200, clientY: 150 })
    fireEvent.pointerUp(canvas, { pointerId: 1, clientX: 200, clientY: 150 })
    expect(selected).toEqual(['doc-1'])

    fireEvent.pointerDown(canvas, { pointerId: 2, clientX: 200, clientY: 150 })
    fireEvent.pointerMove(canvas, { pointerId: 2, clientX: 260, clientY: 150 })
    fireEvent.pointerUp(canvas, { pointerId: 2, clientX: 260, clientY: 150 })
    expect(selected).toEqual(['doc-1'])

    // Away from any node, a click selects nothing.
    fireEvent.pointerDown(canvas, { pointerId: 3, clientX: 10, clientY: 10 })
    fireEvent.pointerUp(canvas, { pointerId: 3, clientX: 10, clientY: 10 })
    expect(selected).toEqual(['doc-1'])
  } finally {
    rect.mockRestore()
  }
})
