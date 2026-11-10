import { onCleanup, onMount } from 'solid-js'

/** Track the height of mounted, uniformly sized virtual-list rows. */
export function createMeasuredRows<Row extends HTMLElement>(onHeight: (height: number) => void) {
  const rows = new Set<Row>()
  let observer: ResizeObserver | undefined
  const measure = () => {
    const height = rows.values().next().value?.getBoundingClientRect().height
    if (height && height > 0) onHeight(height)
  }
  onMount(() => {
    observer = new ResizeObserver(measure)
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
      queueMicrotask(measure)
    },
    unregister(row: Row) {
      rows.delete(row)
      observer?.unobserve(row)
    },
  }
}
