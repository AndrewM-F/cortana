import { onCleanup } from 'solid-js'

/** Ignore results from superseded operations and from disposed owners. */
export function createLatestAsync() {
  let revision = 0
  let active = true
  onCleanup(() => {
    active = false
  })
  return {
    start() {
      const ticket = ++revision
      return () => active && ticket === revision
    },
    invalidate() {
      revision++
    },
  }
}
