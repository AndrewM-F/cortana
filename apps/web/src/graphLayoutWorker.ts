/// <reference lib="webworker" />
// Runs the graph explorer's force layout off the main thread. The page keeps
// the node order and seeds positions (ForceLayout.sync), sends a snapshot here,
// and draws whatever positions come back for the snapshot it last sent.
import { ForceLayout, type LayoutSnapshot } from './graphLayout'

export type LayoutRequest =
  | { type: 'sync'; version: number; state: LayoutSnapshot }
  | { type: 'stop' }
export type LayoutUpdate = {
  version: number
  x: Float64Array<ArrayBuffer>
  y: Float64Array<ArrayBuffer>
  alpha: number
}

const SLICE_MS = 12
const scope = self as unknown as DedicatedWorkerGlobalScope
const layout = new ForceLayout()
let version = -1
let timer: ReturnType<typeof setTimeout> | undefined

function step() {
  timer = undefined
  layout.run(SLICE_MS)
  const update: LayoutUpdate = {
    version,
    x: layout.x.slice(),
    y: layout.y.slice(),
    alpha: layout.alpha,
  }
  scope.postMessage(update, [update.x.buffer, update.y.buffer])
  if (!layout.settled) timer = setTimeout(step, 0)
}

scope.addEventListener('message', (event: MessageEvent<LayoutRequest>) => {
  const request = event.data
  if (timer !== undefined) clearTimeout(timer)
  timer = undefined
  if (request.type === 'stop') return
  version = request.version
  layout.restore(request.state)
  step()
})
