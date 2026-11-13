import { onCleanup, onMount } from 'solid-js'

/** Track the height of mounted, uniformly sized virtual-list rows. */
export function createMeasuredRows<Row extends HTMLElement>(onHeight: (height: number) => void) {
  const rows = new Set<Row>()
  let observer: ResizeObserver | undefined
  let measureQueued = false
  const report = (height: number | undefined) => {
    if (height && height > 0) onHeight(height)
  }
  // A synchronous read forces layout, so it runs at most once per microtask
  // however many rows register in the same render pass.
  const measure = () => {
    measureQueued = false
    report(rows.values().next().value?.getBoundingClientRect().height)
  }
  const queueMeasure = () => {
    if (measureQueued) return
    measureQueued = true
    queueMicrotask(measure)
  }
  onMount(() => {
    observer = new ResizeObserver((entries) => {
      // The observer already carries the laid-out size; reading it back with
      // getBoundingClientRect would force a second layout.
      const entry = entries.find((item) => rows.has(item.target as Row))
      const size = entry?.borderBoxSize?.[0]?.blockSize
      if (size !== undefined) report(size)
      else measure()
    })
    for (const row of rows) observer.observe(row)
    measure()
    onCleanup(() => {
      observer?.disconnect()
      observer = undefined
      rows.clear()
    })
  })
  return {
    register(row: Row) {
      rows.add(row)
      observer?.observe(row)
      // Refs can run before the row is attached or its attributes are applied.
      queueMeasure()
    },
    unregister(row: Row) {
      rows.delete(row)
      observer?.unobserve(row)
    },
  }
}
