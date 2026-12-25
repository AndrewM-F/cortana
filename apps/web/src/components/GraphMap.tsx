import { Maximize, ZoomIn, ZoomOut } from '@lucide/solid'
import { createEffect, onCleanup, onSettled } from 'solid-js'

import { ActionButton } from '@adea-ai/ui/components/composites/action-button'
import { ForceLayout, layoutTransfer } from '../graphLayout'
import type { LayoutRequest, LayoutUpdate } from '../graphLayoutWorker'
import type { BrainGraphNode, BrainGraphPage } from '../types'

// Layout work per animation frame when no worker is available. One tick on
// 10k nodes fits a throttled frame (see graphLayout.test.ts).
const FRAME_BUDGET_MS = 4
const MIN_SCALE = 0.05
const MAX_SCALE = 8
const NODE_RADIUS = 4
const DRAG_THRESHOLD = 4
const PATH_CHUNK = 512
const LARGE_GRAPH = 2000

// Draw order: documents and other leaves first, so workspaces and sources stay on top.
const KIND_ORDER = [
  [0, 'other'],
  [1, 'source'],
  [2, 'workspace'],
] as const

type Palette = Record<'workspace' | 'source' | 'other' | 'edge' | 'selected', string>

function startLayoutWorker(): Worker | undefined {
  if (typeof Worker !== 'function' || typeof window === 'undefined') return undefined
  try {
    return new Worker(new URL('../graphLayoutWorker.ts', import.meta.url), { type: 'module' })
  } catch {
    return undefined
  }
}

function prefersReducedMotion(): boolean {
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  )
}

function kindCode(kind: BrainGraphNode['kind'] | undefined): number {
  if (kind === 'workspace' || kind === 'repository') return 2
  return kind === 'source' ? 1 : 0
}

function readPalette(element: Element): Palette {
  const style = getComputedStyle(element)
  const token = (name: string, fallback: string) => style.getPropertyValue(name).trim() || fallback
  return {
    workspace: token('--primary', '#4f46e5'),
    source: token('--chart-2', '#0d9488'),
    other: token('--muted-foreground', '#71717a'),
    edge: token('--border', '#d4d4d8'),
    selected: token('--ring', '#f59e0b'),
  }
}

/**
 * Canvas map of every loaded graph page, laid out with an incremental force
 * simulation. Pages appended by "Load more" grow the map in place.
 */
export default function GraphMap(props: {
  nodes: readonly BrainGraphNode[]
  edges: BrainGraphPage['edges']
  selectedId: string | null
  onSelect: (node: BrainGraphNode) => void
}) {
  const layout = new ForceLayout()
  let canvas: HTMLCanvasElement | undefined
  let frame = 0
  let width = 0
  let height = 0
  let scale = 1
  let offsetX = 0
  let offsetY = 0
  // Until the viewer pans or zooms, the view keeps the whole graph in frame.
  let followLayout = true
  let palette: Palette | undefined
  const byId = new Map<string, BrainGraphNode>()
  // Node kind per layout index, so a frame draws without per-node map lookups.
  let kinds = new Uint8Array(0)

  const fit = () => {
    if (layout.size === 0 || width === 0) return
    const { minX, minY, maxX, maxY } = layout.bounds()
    const padding = 24
    const spanX = Math.max(maxX - minX, 1)
    const spanY = Math.max(maxY - minY, 1)
    scale = Math.min(
      MAX_SCALE,
      Math.max(
        MIN_SCALE,
        Math.min((width - padding * 2) / spanX, (height - padding * 2) / spanY, 2)
      )
    )
    offsetX = width / 2 - ((minX + maxX) / 2) * scale
    offsetY = height / 2 - ((minY + maxY) / 2) * scale
  }

  const draw = () => {
    if (!canvas) return
    const context = canvas.getContext('2d')
    if (!context) return
    palette ??= readPalette(canvas)
    const ratio = globalThis.devicePixelRatio || 1
    context.setTransform(ratio, 0, 0, ratio, 0, 0)
    context.clearRect(0, 0, width, height)
    const { x, y, links } = layout
    context.lineWidth = 1
    context.strokeStyle = palette.edge
    context.beginPath()
    for (let link = 0; link < links.length; link += 2) {
      const a = links[link]!
      const b = links[link + 1]!
      context.moveTo(x[a]! * scale + offsetX, y[a]! * scale + offsetY)
      context.lineTo(x[b]! * scale + offsetX, y[b]! * scale + offsetY)
      // Short paths rasterize much faster than one path with every edge.
      if (link % PATH_CHUNK === PATH_CHUNK - 2) {
        context.stroke()
        context.beginPath()
      }
    }
    context.stroke()
    const radius = Math.max(1.5, Math.min(NODE_RADIUS * scale, 10))
    // Zoomed out, a node is a few pixels wide: squares look the same and
    // rasterize far faster than thousands of anti-aliased arcs.
    const square = radius < 3
    for (const [code, kind] of KIND_ORDER) {
      context.fillStyle = palette[kind]
      context.beginPath()
      for (let node = 0; node < kinds.length; node++) {
        if (kinds[node] !== code) continue
        const px = x[node]! * scale + offsetX
        const py = y[node]! * scale + offsetY
        if (px < -radius || py < -radius || px > width + radius || py > height + radius) continue
        if (square) {
          context.fillRect(px - radius, py - radius, radius * 2, radius * 2)
        } else {
          context.moveTo(px + radius, py)
          context.arc(px, py, radius, 0, Math.PI * 2)
        }
      }
      context.fill()
    }
    const selected = props.selectedId === null ? -1 : layout.indexOf(props.selectedId)
    if (selected >= 0) {
      context.strokeStyle = palette.selected
      context.lineWidth = 2
      context.beginPath()
      context.arc(
        x[selected]! * scale + offsetX,
        y[selected]! * scale + offsetY,
        radius + 3,
        0,
        Math.PI * 2
      )
      context.stroke()
    }
  }

  // The simulation runs in a worker, so the main thread only draws. Without a
  // worker (tests, or a runtime that refuses one) it runs here in per-frame
  // slices, and a large graph redraws every few frames while it moves.
  let worker: Worker | undefined = startLayoutWorker()
  let version = 0
  // `dirty`: positions moved; `interacted`: the viewer changed the view.
  let dirty = false
  let interacted = false
  let moves = 0
  // With reduced motion the nodes jump once to where they settle.
  const layoutMoved = () => {
    if (!layout.settled && prefersReducedMotion()) return
    if (followLayout) fit()
    dirty = true
  }
  const loop = () => {
    frame = 0
    const local = worker === undefined && !layout.settled
    if (local) {
      layout.run(FRAME_BUDGET_MS)
      layoutMoved()
    }
    // A large moving graph redraws on every third frame at most, so canvas
    // raster (on the main thread where it is not GPU backed) leaves room in
    // each frame. Pan, zoom and selection draw on the next frame.
    const stride = !layout.settled && layout.size > LARGE_GRAPH ? 3 : 1
    if (interacted || (dirty && ++moves % stride === 0) || layout.settled) {
      if (dirty || interacted) draw()
      dirty = false
      interacted = false
    }
    if (dirty) schedule()
    if (worker === undefined && !layout.settled) schedule()
  }

  const schedule = () => {
    if (frame === 0 && typeof requestAnimationFrame === 'function') {
      frame = requestAnimationFrame(loop)
    }
  }

  const invalidate = () => {
    interacted = true
    schedule()
  }

  const fallBackToMainThread = () => {
    worker?.terminate()
    worker = undefined
    schedule()
  }
  if (worker) {
    worker.addEventListener('message', (event: MessageEvent<LayoutUpdate>) => {
      const update = event.data
      if (update.version !== version || !layout.adopt(update.x, update.y, update.alpha)) return
      layoutMoved()
      if (dirty) schedule()
    })
    worker.addEventListener('error', fallBackToMainThread)
  }

  onCleanup(() => {
    worker?.terminate()
    worker = undefined
    if (frame !== 0) cancelAnimationFrame(frame)
    frame = 0
  })

  createEffect(
    () => [props.nodes, props.edges] as const,
    ([nodes, edges]) => {
      byId.clear()
      for (const node of nodes) byId.set(node.id, node)
      const { added } = layout.sync(nodes, edges)
      // Nothing the viewer had panned or zoomed to is left: frame the new set
      // instead of showing the empty spot where the old one was.
      if (added > 0 && added === layout.size) {
        followLayout = true
        fit()
      }
      kinds = new Uint8Array(layout.size)
      layout.ids.forEach((id, index) => {
        kinds[index] = kindCode(byId.get(id)?.kind)
      })
      version++
      if (worker) {
        try {
          const state = layout.snapshot()
          const request: LayoutRequest = { type: 'sync', version, state }
          worker.postMessage(request, layoutTransfer(state))
        } catch {
          fallBackToMainThread()
        }
      }
      invalidate()
    }
  )
  createEffect(
    () => props.selectedId,
    () => invalidate()
  )

  const resize = () => {
    if (!canvas) return
    const rect = canvas.getBoundingClientRect()
    width = rect.width
    height = rect.height
    const ratio = globalThis.devicePixelRatio || 1
    canvas.width = Math.round(width * ratio)
    canvas.height = Math.round(height * ratio)
    palette = undefined
    if (followLayout) fit()
    draw()
  }

  const zoomAt = (factor: number, cx = width / 2, cy = height / 2) => {
    const next = Math.min(MAX_SCALE, Math.max(MIN_SCALE, scale * factor))
    offsetX = cx - ((cx - offsetX) * next) / scale
    offsetY = cy - ((cy - offsetY) * next) / scale
    scale = next
    followLayout = false
    invalidate()
  }

  onSettled(() => {
    if (!canvas) return
    const element = canvas
    const observer = typeof ResizeObserver === 'function' ? new ResizeObserver(resize) : undefined
    observer?.observe(element)
    resize()
    let pointer: { id: number; x: number; y: number; moved: boolean } | null = null
    const down = (event: PointerEvent) => {
      pointer = { id: event.pointerId, x: event.clientX, y: event.clientY, moved: false }
      element.setPointerCapture?.(event.pointerId)
    }
    const move = (event: PointerEvent) => {
      if (!pointer || pointer.id !== event.pointerId) return
      const dx = event.clientX - pointer.x
      const dy = event.clientY - pointer.y
      if (!pointer.moved && Math.hypot(dx, dy) < DRAG_THRESHOLD) return
      pointer.moved = true
      pointer.x = event.clientX
      pointer.y = event.clientY
      offsetX += dx
      offsetY += dy
      followLayout = false
      invalidate()
    }
    const up = (event: PointerEvent) => {
      if (!pointer || pointer.id !== event.pointerId) return
      const clicked = !pointer.moved
      pointer = null
      if (!clicked) return
      const rect = element.getBoundingClientRect()
      const px = (event.clientX - rect.left - offsetX) / scale
      const py = (event.clientY - rect.top - offsetY) / scale
      const hit = layout.nodeAt(px, py, (NODE_RADIUS + 4) / Math.min(scale, 1))
      const node = hit >= 0 ? byId.get(layout.ids[hit]!) : undefined
      if (node) props.onSelect(node)
    }
    // The system took the pointer over (a gesture, a dropped touch): not a click.
    const cancel = (event: PointerEvent) => {
      if (pointer?.id === event.pointerId) pointer = null
    }
    const wheel = (event: WheelEvent) => {
      event.preventDefault()
      const rect = element.getBoundingClientRect()
      zoomAt(Math.exp(-event.deltaY * 0.0015), event.clientX - rect.left, event.clientY - rect.top)
    }
    element.addEventListener('pointerdown', down)
    element.addEventListener('pointermove', move)
    element.addEventListener('pointerup', up)
    element.addEventListener('pointercancel', cancel)
    element.addEventListener('wheel', wheel, { passive: false })
    return () => {
      observer?.disconnect()
      element.removeEventListener('pointerdown', down)
      element.removeEventListener('pointermove', move)
      element.removeEventListener('pointerup', up)
      element.removeEventListener('pointercancel', cancel)
      element.removeEventListener('wheel', wheel)
    }
  })

  return (
    <div class="graph-map" data-graph-map="">
      {/* Pointer-only surface: every node stays reachable from the filter
          and the node list view, and the zoom controls below take the keyboard. */}
      <canvas
        ref={(element) => (canvas = element)}
        class="graph-map-canvas"
        aria-hidden="true"
        data-node-count={String(props.nodes.length)}
      />
      <div class="graph-map-zoom">
        <ActionButton
          variant="outline"
          size="icon-sm"
          aria-label="Zoom in"
          tooltip="Zoom in"
          onClick={() => zoomAt(1.4)}
        >
          <ZoomIn aria-hidden="true" />
        </ActionButton>
        <ActionButton
          variant="outline"
          size="icon-sm"
          aria-label="Zoom out"
          tooltip="Zoom out"
          onClick={() => zoomAt(1 / 1.4)}
        >
          <ZoomOut aria-hidden="true" />
        </ActionButton>
        <ActionButton
          variant="outline"
          size="icon-sm"
          aria-label="Fit graph"
          tooltip="Fit the whole graph"
          onClick={() => {
            followLayout = true
            fit()
            invalidate()
          }}
        >
          <Maximize aria-hidden="true" />
        </ActionButton>
      </div>
    </div>
  )
}
