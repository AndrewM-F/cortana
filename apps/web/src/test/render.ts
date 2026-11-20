import { afterEach } from 'bun:test'
import {
  fireEvent as domFireEvent,
  getQueriesForElement,
  prettyDOM,
  screen,
  waitFor,
  within,
} from '@testing-library/dom'
import { createRoot, flush, getOwner, type Owner } from 'solid-js'
import { render as solidRender, type JSX } from '@solidjs/web'

/**
 * Solid 2 test rendering on Testing Library's DOM queries, in place of
 * solid-testing-library (Solid 1 only).
 *
 * Solid 2 applies writes on the next microtask, not at once. `render`,
 * `renderHook` and every `fireEvent` call therefore `flush()` before they
 * return, so a synchronous assertion right after them sees the committed DOM,
 * as it did under Solid 1. Writes made directly in a test still need their own
 * `flush()`.
 */

type Mounted = { container: HTMLElement; dispose: () => void }
const mounted = new Set<Mounted>()

export type RenderOptions = {
  /** Where the tree mounts. Defaults to a new div appended to `document.body`. */
  container?: HTMLElement
  /** The element queries are bound to. Defaults to `document.body`. */
  baseElement?: HTMLElement
}

export function render(ui: () => JSX.Element, options: RenderOptions = {}) {
  const baseElement = options.baseElement ?? document.body
  const container = options.container ?? baseElement.appendChild(document.createElement('div'))
  const dispose = solidRender(ui, container)
  const entry: Mounted = { container, dispose }
  mounted.add(entry)
  flush()
  return {
    container,
    baseElement,
    unmount() {
      if (!mounted.delete(entry)) return
      entry.dispose()
      flush()
    },
    debug(element: Element = baseElement) {
      console.log(prettyDOM(element))
    },
    asFragment() {
      const template = document.createElement('template')
      template.innerHTML = container.innerHTML
      return template.content
    },
    ...getQueriesForElement(baseElement),
  }
}

export function renderHook<Result>(hook: () => Result) {
  let result!: Result
  let owner: Owner | null = null
  let dispose!: () => void
  createRoot((disposeRoot) => {
    dispose = disposeRoot
    owner = getOwner()
    result = hook()
  })
  const entry: Mounted = { container: document.createElement('div'), dispose }
  mounted.add(entry)
  flush()
  return {
    result,
    owner,
    cleanup() {
      if (!mounted.delete(entry)) return
      entry.dispose()
      flush()
    },
  }
}

/** Unmount everything `render` and `renderHook` created, and remove their containers. */
export function cleanup() {
  for (const entry of mounted) {
    entry.dispose()
    if (entry.container.parentNode === document.body) entry.container.remove()
  }
  mounted.clear()
  flush()
}

// Each test file starts from an empty page, as solid-testing-library's own
// automatic cleanup did.
afterEach(cleanup)

type FireEvent = typeof domFireEvent

/**
 * Testing Library's `fireEvent`, between two `flush()` calls. The first commits
 * writes still waiting for their microtask (a fetch that resolved in the same
 * tick as a `findBy` query), as they would be before a real input event
 * arrives; the second puts the handler's own writes on screen.
 */
export const fireEvent = new Proxy(domFireEvent, {
  apply(target, thisArg, args: Parameters<FireEvent>) {
    flush()
    const outcome = Reflect.apply(target, thisArg, args) as boolean
    flush()
    return outcome
  },
  get(target, property, receiver) {
    const value = Reflect.get(target, property, receiver)
    if (typeof value !== 'function') return value
    return (...args: unknown[]) => {
      flush()
      const outcome = value(...args)
      flush()
      return outcome
    }
  },
}) as FireEvent

export { screen, waitFor, within }
