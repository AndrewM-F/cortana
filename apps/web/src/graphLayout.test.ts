import { describe, expect, test } from 'bun:test'

import { ForceLayout, layoutTransfer, type LayoutEdge, type LayoutNode } from './graphLayout'
import type { LayoutUpdate } from './graphLayoutWorker'

// A synthetic corpus shaped like /v1/graph pages: workspaces own sources, sources
// own documents, and documents link to a few earlier documents.
function syntheticPages(total: number, pageSize: number) {
  const pages: { nodes: LayoutNode[]; edges: LayoutEdge[] }[] = []
  for (let offset = 0; offset < total; offset += pageSize) {
    const nodes: LayoutNode[] = []
    const edges: LayoutEdge[] = []
    for (let index = offset; index < Math.min(total, offset + pageSize); index++) {
      nodes.push({ id: `n${index}` })
      if (index > 0) edges.push({ source: `n${Math.floor(index / 8)}`, target: `n${index}` })
      if (index > 50)
        edges.push({ source: `n${(index * 7919) % (index - 1)}`, target: `n${index}` })
    }
    pages.push({ nodes, edges })
  }
  return pages
}

function accumulate(pages: ReturnType<typeof syntheticPages>, count: number) {
  return {
    nodes: pages.slice(0, count).flatMap((page) => page.nodes),
    edges: pages.slice(0, count).flatMap((page) => page.edges),
  }
}

function median(values: number[]): number {
  const sorted = values.toSorted((a, b) => a - b)
  return sorted[Math.floor(sorted.length / 2)]!
}

describe('ForceLayout', () => {
  test('keeps placed nodes where they are when the next page arrives', () => {
    const pages = syntheticPages(400, 200)
    const layout = new ForceLayout()
    const first = accumulate(pages, 1)
    expect(layout.sync(first.nodes, first.edges)).toEqual({ added: 200, removed: 0 })
    while (!layout.settled) layout.tick()
    const before = new Map(layout.ids.map((id, index) => [id, [layout.x[index], layout.y[index]]]))

    const both = accumulate(pages, 2)
    expect(layout.sync(both.nodes, both.edges)).toEqual({ added: 200, removed: 0 })
    for (const [id, position] of before) {
      const index = layout.indexOf(id)
      expect([layout.x[index], layout.y[index]]).toEqual(position)
    }
    // The next page reheats the layout gently instead of restarting it.
    expect(layout.alpha).toBeLessThan(1)
    expect(layout.alpha).toBeGreaterThan(0.1)
  })

  test('seeds a new node beside its placed neighbour', () => {
    const layout = new ForceLayout()
    layout.sync([{ id: 'a' }], [])
    while (!layout.settled) layout.tick()
    layout.sync([{ id: 'a' }, { id: 'b' }], [{ source: 'a', target: 'b' }])
    const a = layout.indexOf('a')
    const b = layout.indexOf('b')
    const distance = Math.hypot(layout.x[a]! - layout.x[b]!, layout.y[a]! - layout.y[b]!)
    expect(distance).toBeCloseTo(30, 5)
  })

  test('drops nodes that leave and ignores dangling or duplicate records', () => {
    const layout = new ForceLayout()
    layout.sync([{ id: 'a' }, { id: 'b' }, { id: 'a' }], [{ source: 'a', target: 'missing' }])
    expect(layout.size).toBe(2)
    expect(layout.links.length).toBe(0)
    expect(layout.sync([{ id: 'b' }], [])).toEqual({ added: 0, removed: 1 })
    expect(layout.indexOf('a')).toBe(-1)
  })

  test('separates nodes and pulls linked nodes together', () => {
    const layout = new ForceLayout()
    const nodes = Array.from({ length: 40 }, (_, index) => ({ id: `n${index}` }))
    const edges = [{ source: 'n0', target: 'n39' }]
    layout.sync(nodes, edges)
    while (!layout.settled) layout.tick()
    let closest = Infinity
    for (let a = 0; a < layout.size; a++) {
      for (let b = a + 1; b < layout.size; b++) {
        closest = Math.min(
          closest,
          Math.hypot(layout.x[a]! - layout.x[b]!, layout.y[a]! - layout.y[b]!)
        )
      }
    }
    expect(closest).toBeGreaterThan(5)
    const n0 = layout.indexOf('n0')
    const n39 = layout.indexOf('n39')
    expect(Math.hypot(layout.x[n0]! - layout.x[n39]!, layout.y[n0]! - layout.y[n39]!)).toBeLessThan(
      80
    )
  })

  test('is deterministic for the same pages', () => {
    const pages = syntheticPages(300, 100)
    const run = () => {
      const layout = new ForceLayout()
      for (let count = 1; count <= pages.length; count++) {
        const loaded = accumulate(pages, count)
        layout.sync(loaded.nodes, loaded.edges)
        for (let tick = 0; tick < 20; tick++) layout.tick()
      }
      return Array.from(layout.x)
    }
    expect(run()).toEqual(run())
  })

  test('respects the per-frame time budget', () => {
    const layout = new ForceLayout()
    const loaded = accumulate(syntheticPages(1000, 1000), 1)
    layout.sync(loaded.nodes, loaded.edges)
    let clock = 0
    // Each tick "costs" 3ms on this fake clock, so a 4ms budget fits two ticks.
    const ticks = layout.run(4, () => (clock += 3))
    expect(ticks).toBe(2)
  })

  test('finds the node under the pointer', () => {
    const layout = new ForceLayout()
    layout.sync([{ id: 'a' }, { id: 'b' }], [])
    const b = layout.indexOf('b')
    expect(layout.nodeAt(layout.x[b]! + 1, layout.y[b]!, 4)).toBe(b)
    expect(layout.nodeAt(10_000, 10_000, 4)).toBe(-1)
  })

  // M5-03 acceptance: 10k nodes paged without jank at 4x CPU throttle. The
  // layout runs in a worker, and the main thread only merges pages and draws.
  // Wall-clock bounds flake on a loaded CI host, so the cost is pinned as work:
  // a tick compares a bounded number of node pairs per node (grid repulsion,
  // not all pairs), and the wall-clock bound only catches gross regressions.
  test('pages 10k nodes in with linear tick cost', () => {
    const pages = syntheticPages(10_000, 500)
    const layout = new ForceLayout()
    const pairsPerNode: number[] = []
    const tickTimes: number[] = []
    for (let count = 1; count <= pages.length; count++) {
      const loaded = accumulate(pages, count)
      expect(layout.sync(loaded.nodes, loaded.edges).added).toBe(500)
      for (let frame = 0; frame < 5; frame++) {
        const started = performance.now()
        layout.tick()
        tickTimes.push(performance.now() - started)
        pairsPerNode.push(layout.pairChecks / layout.size)
      }
    }
    expect(layout.size).toBe(10_000)
    // All pairs would be ~5,000 per node at this size.
    expect(Math.max(...pairsPerNode.slice(-25))).toBeLessThan(100)
    expect(median(tickTimes.slice(-25))).toBeLessThan(50)
    for (let index = 0; index < layout.size; index++) {
      expect(Number.isFinite(layout.x[index]!) && Number.isFinite(layout.y[index]!)).toBe(true)
    }
  })
})

describe('graph layout worker', () => {
  test('settles a synced snapshot off the main thread and tags updates with its version', async () => {
    const layout = new ForceLayout()
    const loaded = accumulate(syntheticPages(200, 200), 1)
    layout.sync(loaded.nodes, loaded.edges)
    const worker = new Worker(new URL('./graphLayoutWorker.ts', import.meta.url), {
      type: 'module',
    })
    try {
      const settled = new Promise<LayoutUpdate>((resolve, reject) => {
        worker.addEventListener('error', reject)
        worker.addEventListener('message', (event: MessageEvent<LayoutUpdate>) => {
          if (event.data.alpha < 0.01) resolve(event.data)
        })
      })
      const state = layout.snapshot()
      worker.postMessage({ type: 'sync', version: 7, state }, layoutTransfer(state))
      const update = await settled
      expect(update.version).toBe(7)
      expect(update.x.length).toBe(200)
      expect(layout.adopt(update.x, update.y, update.alpha)).toBe(true)
      expect(layout.settled).toBe(true)
      expect(Array.from(layout.x).every(Number.isFinite)).toBe(true)
      // Positions for another node set are refused.
      expect(layout.adopt(new Float64Array(3), new Float64Array(3), 0)).toBe(false)
    } finally {
      worker.terminate()
    }
  })
})
