/**
 * Incremental force-directed layout for the paged graph explorer.
 *
 * Pages from `/v1/graph` arrive one at a time. `sync` keeps every node that is
 * already placed where it is and seeds new nodes next to a placed neighbour, so
 * loading the next page grows the map instead of reshuffling it. `run` spends
 * at most a fixed time budget per call, so a caller can advance the layout one
 * slice per animation frame and the page stays responsive with 10k nodes.
 *
 * Repulsion uses a uniform grid (cells as wide as the repulsion cutoff), so a
 * tick costs O(nodes + edges) instead of O(nodes²).
 */

export type LayoutNode = { readonly id: string }
export type LayoutEdge = { readonly source: string; readonly target: string }
export type LayoutSnapshot = {
  ids: string[]
  x: Float64Array<ArrayBuffer>
  y: Float64Array<ArrayBuffer>
  vx: Float64Array<ArrayBuffer>
  vy: Float64Array<ArrayBuffer>
  links: Int32Array<ArrayBuffer>
  alpha: number
}

/** A snapshot's buffers, moved instead of copied when it is posted to a worker. */
export function layoutTransfer(state: LayoutSnapshot): ArrayBuffer[] {
  return [state.x.buffer, state.y.buffer, state.vx.buffer, state.vy.buffer, state.links.buffer]
}

const LINK_DISTANCE = 30
const LINK_STRENGTH = 0.08
const REPULSION = 900
const REPULSION_CUTOFF = 45
const GRAVITY = 0.004
const VELOCITY_DECAY = 0.6
const ALPHA_DECAY = 0.985
const ALPHA_MIN = 0.01
const REHEAT_ALPHA = 0.4
const MAX_GRID_CELLS = 1 << 18
const MAX_SPEED = 40
const FORWARD_NEIGHBOURS = [
  [1, 0],
  [-1, 1],
  [0, 1],
  [1, 1],
] as const

// A stable per-id jitter, so tests and repeated loads place nodes identically.
function hash(id: string): number {
  let value = 2166136261
  for (let index = 0; index < id.length; index++) {
    value ^= id.charCodeAt(index)
    value = Math.imul(value, 16777619)
  }
  return value >>> 0
}

export class ForceLayout {
  ids: string[] = []
  x = new Float64Array(0)
  y = new Float64Array(0)
  /** Flat [source, target, source, target, ...] node indexes of the current edges. */
  links = new Int32Array(0)
  alpha = 1
  /** Node pairs the last tick compared for repulsion (a cost measure for tests). */
  pairChecks = 0
  private vx = new Float64Array(0)
  private vy = new Float64Array(0)
  private index = new Map<string, number>()
  private cellStart = new Int32Array(0)
  private cellFill = new Int32Array(0)
  private cellItems = new Int32Array(0)
  private cellOf = new Int32Array(0)

  get size(): number {
    return this.ids.length
  }

  get settled(): boolean {
    return this.alpha < ALPHA_MIN
  }

  indexOf(id: string): number {
    return this.index.get(id) ?? -1
  }

  /** Replace the node and edge set, keeping the positions of nodes that stay. */
  sync(
    nodes: readonly LayoutNode[],
    edges: readonly LayoutEdge[]
  ): { added: number; removed: number } {
    const previous = this.index
    const oldX = this.x
    const oldY = this.y
    const oldVx = this.vx
    const oldVy = this.vy
    const ids: string[] = []
    const index = new Map<string, number>()
    for (const node of nodes) {
      if (index.has(node.id)) continue
      index.set(node.id, ids.length)
      ids.push(node.id)
    }
    const x = new Float64Array(ids.length)
    const y = new Float64Array(ids.length)
    const vx = new Float64Array(ids.length)
    const vy = new Float64Array(ids.length)
    const placed = new Uint8Array(ids.length)
    let kept = 0
    for (let next = 0; next < ids.length; next++) {
      const old = previous.get(ids[next]!)
      if (old === undefined) continue
      x[next] = oldX[old]!
      y[next] = oldY[old]!
      vx[next] = oldVx[old]!
      vy[next] = oldVy[old]!
      placed[next] = 1
      kept++
    }

    const links: number[] = []
    for (const edge of edges) {
      const source = index.get(edge.source)
      const target = index.get(edge.target)
      if (source === undefined || target === undefined || source === target) continue
      links.push(source, target)
    }

    // Seed each new node beside a placed neighbour; repeat so chains of new
    // nodes grow outward from the placed part of the graph.
    let pending = ids.length - kept
    for (let pass = 0; pending > 0 && pass < 4; pass++) {
      let progressed = false
      for (let link = 0; link < links.length; link += 2) {
        const a = links[link]!
        const b = links[link + 1]!
        const [from, to] = placed[a] && !placed[b] ? [a, b] : placed[b] && !placed[a] ? [b, a] : []
        if (from === undefined || to === undefined) continue
        const angle = (hash(ids[to]!) % 6283) / 1000
        x[to] = x[from]! + Math.cos(angle) * LINK_DISTANCE
        y[to] = y[from]! + Math.sin(angle) * LINK_DISTANCE
        placed[to] = 1
        pending--
        progressed = true
      }
      if (!progressed) break
    }
    // Unconnected new nodes go on a golden-angle spiral around the centre.
    let spiral = kept
    for (let node = 0; pending > 0 && node < ids.length; node++) {
      if (placed[node]) continue
      const radius = LINK_DISTANCE * 0.6 * Math.sqrt(spiral + 0.5)
      const angle = spiral * 2.399963229728653 + (hash(ids[node]!) % 1000) / 5000
      x[node] = Math.cos(angle) * radius
      y[node] = Math.sin(angle) * radius
      placed[node] = 1
      spiral++
      pending--
    }

    const added = ids.length - kept
    const removed = previous.size - kept
    this.ids = ids
    this.index = index
    this.x = x
    this.y = y
    this.vx = vx
    this.vy = vy
    this.links = Int32Array.from(links)
    this.cellOf = new Int32Array(ids.length)
    this.cellItems = new Int32Array(ids.length)
    if (added > 0 || removed > 0) {
      // A first load starts hot; a later page warms the layout without
      // throwing away what the viewer has already seen.
      this.alpha = kept === 0 ? 1 : Math.max(this.alpha, REHEAT_ALPHA)
    }
    return { added, removed }
  }

  /** One simulation step. */
  tick(): void {
    const n = this.ids.length
    if (n === 0) {
      this.alpha = 0
      return
    }
    const { x, y, vx, vy } = this
    const alpha = this.alpha

    // Bucket nodes into a grid of cutoff-sized cells (counting sort).
    let minX = Infinity
    let minY = Infinity
    let maxX = -Infinity
    let maxY = -Infinity
    for (let node = 0; node < n; node++) {
      const px = x[node]!
      const py = y[node]!
      if (px < minX) minX = px
      if (px > maxX) maxX = px
      if (py < minY) minY = py
      if (py > maxY) maxY = py
    }
    let cell = REPULSION_CUTOFF
    let columns = Math.floor((maxX - minX) / cell) + 1
    let rows = Math.floor((maxY - minY) / cell) + 1
    if (columns * rows > MAX_GRID_CELLS) {
      cell = Math.max((maxX - minX) / 511, (maxY - minY) / 511, cell)
      columns = Math.floor((maxX - minX) / cell) + 1
      rows = Math.floor((maxY - minY) / cell) + 1
    }
    const cells = columns * rows
    if (this.cellStart.length < cells + 1) {
      this.cellStart = new Int32Array(cells + 1)
      this.cellFill = new Int32Array(cells + 1)
    }
    const start = this.cellStart
    start.fill(0, 0, cells + 1)
    const cellOf = this.cellOf
    for (let node = 0; node < n; node++) {
      const column = Math.floor((x[node]! - minX) / cell)
      const row = Math.floor((y[node]! - minY) / cell)
      const id = row * columns + column
      cellOf[node] = id
      start[id + 1]!++
    }
    for (let id = 0; id < cells; id++) start[id + 1]! += start[id]!
    const fill = this.cellFill
    fill.set(start)
    const items = this.cellItems
    for (let node = 0; node < n; node++) items[fill[cellOf[node]!]!++] = node

    // Short-range repulsion. Each pair is visited once: pairs inside a cell,
    // then pairs with the four "forward" neighbour cells, applied to both ends.
    const cutoff2 = REPULSION_CUTOFF * REPULSION_CUTOFF
    const strength = REPULSION * alpha
    let pairChecks = 0
    const repel = (node: number, other: number) => {
      pairChecks++
      let dx = x[node]! - x[other]!
      let dy = y[node]! - y[other]!
      let d2 = dx * dx + dy * dy
      if (d2 >= cutoff2) return
      if (d2 < 0.01) {
        // Coincident nodes: split them along a stable direction.
        dx = ((node - other) % 7) + 0.5
        dy = ((other - node) % 5) + 0.5
        d2 = dx * dx + dy * dy
      }
      // Soften the core so near-coincident nodes push apart without blowing up.
      const force = strength / Math.max(d2, 25)
      vx[node]! += dx * force
      vy[node]! += dy * force
      vx[other]! -= dx * force
      vy[other]! -= dy * force
    }
    for (let row = 0; row < rows; row++) {
      for (let column = 0; column < columns; column++) {
        const id = row * columns + column
        const first = start[id]!
        const last = start[id + 1]!
        if (first === last) continue
        for (let slot = first; slot < last; slot++) {
          const node = items[slot]!
          for (let otherSlot = slot + 1; otherSlot < last; otherSlot++)
            repel(node, items[otherSlot]!)
        }
        for (const [dc, dr] of FORWARD_NEIGHBOURS) {
          const c = column + dc
          const r = row + dr
          if (c < 0 || c >= columns || r >= rows) continue
          const neighbour = r * columns + c
          const neighbourLast = start[neighbour + 1]!
          for (let slot = first; slot < last; slot++) {
            const node = items[slot]!
            for (let otherSlot = start[neighbour]!; otherSlot < neighbourLast; otherSlot++) {
              repel(node, items[otherSlot]!)
            }
          }
        }
      }
    }

    this.pairChecks = pairChecks

    // Springs along edges.
    const links = this.links
    for (let link = 0; link < links.length; link += 2) {
      const a = links[link]!
      const b = links[link + 1]!
      const dx = x[b]! - x[a]!
      const dy = y[b]! - y[a]!
      const distance = Math.sqrt(dx * dx + dy * dy) || 1
      const force = ((distance - LINK_DISTANCE) / distance) * LINK_STRENGTH * alpha
      const fx = dx * force
      const fy = dy * force
      vx[a]! += fx
      vy[a]! += fy
      vx[b]! -= fx
      vy[b]! -= fy
    }

    // Weak gravity keeps disconnected components on screen, then integrate.
    const gravity = GRAVITY * alpha
    for (let node = 0; node < n; node++) {
      let nextVx = (vx[node]! - x[node]! * gravity) * VELOCITY_DECAY
      let nextVy = (vy[node]! - y[node]! * gravity) * VELOCITY_DECAY
      const speed = Math.sqrt(nextVx * nextVx + nextVy * nextVy)
      if (speed > MAX_SPEED) {
        nextVx *= MAX_SPEED / speed
        nextVy *= MAX_SPEED / speed
      }
      vx[node] = nextVx
      vy[node] = nextVy
      x[node]! += vx[node]!
      y[node]! += vy[node]!
    }
    this.alpha *= ALPHA_DECAY
  }

  /**
   * Advance until settled or until `budgetMs` has passed. Returns the number of
   * ticks run. At least one tick runs while the layout is still moving.
   */
  run(budgetMs: number, now: () => number = () => performance.now()): number {
    if (this.settled) return 0
    const deadline = now() + budgetMs
    let ticks = 0
    do {
      this.tick()
      ticks++
    } while (!this.settled && now() < deadline)
    return ticks
  }

  /** The node nearest to (px, py) within `radius`, or -1. */
  nodeAt(px: number, py: number, radius: number): number {
    let best = -1
    let bestDistance = radius * radius
    for (let node = 0; node < this.ids.length; node++) {
      const dx = this.x[node]! - px
      const dy = this.y[node]! - py
      const distance = dx * dx + dy * dy
      if (distance <= bestDistance) {
        best = node
        bestDistance = distance
      }
    }
    return best
  }

  /** The simulation state, for handing the layout to a worker. */
  snapshot(): LayoutSnapshot {
    return {
      ids: this.ids,
      x: this.x.slice(),
      y: this.y.slice(),
      vx: this.vx.slice(),
      vy: this.vy.slice(),
      links: this.links.slice(),
      alpha: this.alpha,
    }
  }

  restore(state: LayoutSnapshot): void {
    this.ids = state.ids
    this.index = new Map(state.ids.map((id, index) => [id, index]))
    this.x = state.x
    this.y = state.y
    this.vx = state.vx
    this.vy = state.vy
    this.links = state.links
    this.alpha = state.alpha
    this.cellOf = new Int32Array(state.ids.length)
    this.cellItems = new Int32Array(state.ids.length)
  }

  /** Take positions computed elsewhere (a worker) for the same node order. */
  adopt(x: Float64Array<ArrayBuffer>, y: Float64Array<ArrayBuffer>, alpha: number): boolean {
    if (x.length !== this.ids.length || y.length !== this.ids.length) return false
    this.x = x
    this.y = y
    this.alpha = alpha
    return true
  }

  bounds(): { minX: number; minY: number; maxX: number; maxY: number } {
    let minX = Infinity
    let minY = Infinity
    let maxX = -Infinity
    let maxY = -Infinity
    for (let node = 0; node < this.ids.length; node++) {
      minX = Math.min(minX, this.x[node]!)
      maxX = Math.max(maxX, this.x[node]!)
      minY = Math.min(minY, this.y[node]!)
      maxY = Math.max(maxY, this.y[node]!)
    }
    return this.ids.length === 0
      ? { minX: 0, minY: 0, maxX: 0, maxY: 0 }
      : { minX, minY, maxX, maxY }
  }
}
