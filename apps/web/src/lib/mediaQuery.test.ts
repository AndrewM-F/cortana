import { expect, test } from 'bun:test'
import { createRoot, createSignal } from 'solid-js'
import { createMediaQuery } from './mediaQuery'

test('shares a listener and removes it when the last subscriber leaves each query', () => {
  const original = Object.getOwnPropertyDescriptor(window, 'matchMedia')
  const lists: { query: string; listeners: Set<(event: MediaQueryListEvent) => void> }[] = []
  Object.defineProperty(window, 'matchMedia', {
    configurable: true,
    value: (query: string) => {
      const listeners = new Set<(event: MediaQueryListEvent) => void>()
      lists.push({ query, listeners })
      return {
        matches: false,
        addEventListener: (_type: string, listener: (event: MediaQueryListEvent) => void) =>
          listeners.add(listener),
        removeEventListener: (_type: string, listener: (event: MediaQueryListEvent) => void) =>
          listeners.delete(listener),
      }
    },
  })
  let disposeFirst: (() => void) | undefined
  let disposeSecond: (() => void) | undefined
  try {
    const [query, setQuery] = createSignal('(min-width: 800px)')
    let first!: () => boolean
    let second!: () => boolean
    createRoot((dispose) => {
      disposeFirst = dispose
      first = createMediaQuery(query)
    })
    createRoot((dispose) => {
      disposeSecond = dispose
      second = createMediaQuery(() => '(min-width: 800px)')
    })
    const active = (text: string) =>
      lists.filter((entry) => entry.query === text && entry.listeners.size > 0)
    expect(active('(min-width: 800px)')).toHaveLength(1)
    for (const listener of active('(min-width: 800px)')[0]!.listeners)
      listener({ matches: true } as MediaQueryListEvent)
    expect(first()).toBe(true)
    expect(second()).toBe(true)

    setQuery('(min-width: 900px)')
    expect(active('(min-width: 800px)')).toHaveLength(1)
    expect(active('(min-width: 900px)')).toHaveLength(1)
    disposeSecond?.()
    expect(active('(min-width: 800px)')).toHaveLength(0)
    disposeFirst?.()
    expect(active('(min-width: 900px)')).toHaveLength(0)
  } finally {
    disposeFirst?.()
    disposeSecond?.()
    if (original) Object.defineProperty(window, 'matchMedia', original)
    else Reflect.deleteProperty(window, 'matchMedia')
  }
})
