import { batch, createSignal } from 'solid-js'
import { afterEach, expect, test } from 'bun:test'
import { cleanup, fireEvent, render, screen, waitFor } from 'solid-testing-library'
import { VirtualDocumentList } from './VirtualDocumentList'
import { firstDocumentsPage } from '../test/fixtures'

afterEach(cleanup)

test('keyboard navigation visibly follows the active option without committing selection', () => {
  const documents = firstDocumentsPage.documents.slice(0, 2)
  expect(documents).toHaveLength(2)
  let opened = ''
  render(() => (
    <VirtualDocumentList
      documents={documents}
      selectedDocument={documents[0].id}
      loading={false}
      hasMore={false}
      onSelect={(id) => {
        opened = id
      }}
      onLoadMore={() => {}}
    />
  ))
  const list = screen.getByRole('listbox', { name: 'Documents' })
  list.focus()
  fireEvent.keyDown(list, { key: 'ArrowDown' })
  const options = screen.getAllByRole('option')
  expect(list.getAttribute('aria-activedescendant')).toBe(options[1].id)
  expect(options[1].hasAttribute('data-selected')).toBe(true)
  expect(options[0].hasAttribute('data-selected')).toBe(false)
  expect(options[0].getAttribute('aria-selected')).toBe('true')
  expect(options[1].getAttribute('aria-selected')).toBe('false')
  expect(opened).toBe('')
  fireEvent.keyDown(list, { key: 'Enter' })
  expect(opened).toBe(documents[1].id)
})

test('rows loaded after mount are measured and observed before virtualizing their height', async () => {
  const originalBounds = HTMLElement.prototype.getBoundingClientRect
  const originalObserve = ResizeObserver.prototype.observe
  const observedRows: Element[] = []
  HTMLElement.prototype.getBoundingClientRect = function () {
    return this.hasAttribute('data-m7-document-row')
      ? new DOMRect(0, 0, 200, 48)
      : originalBounds.call(this)
  }
  ResizeObserver.prototype.observe = function (element, options) {
    observedRows.push(element)
    return originalObserve.call(this, element, options)
  }
  try {
    const [documents, setDocuments] = createSignal<typeof firstDocumentsPage.documents>([])
    render(() => (
      <VirtualDocumentList
        documents={documents()}
        selectedDocument=""
        loading={false}
        hasMore={false}
        onSelect={() => {}}
        onLoadMore={() => {}}
      />
    ))
    expect(screen.queryAllByRole('option')).toHaveLength(0)
    setDocuments(
      Array.from({ length: 100 }, (_, index) => ({
        ...firstDocumentsPage.documents[0],
        id: `loaded-${index}`,
      }))
    )
    await waitFor(() =>
      expect(
        observedRows.filter((element) => element.hasAttribute('data-m7-document-row')).length
      ).toBeGreaterThan(0)
    )
    await waitFor(() =>
      expect(
        document.querySelector<HTMLElement>('[data-slot="virtual-window-space"]')?.style.height
      ).toBe('4800px')
    )
    expect(screen.getAllByRole('option').length).toBeLessThan(100)
  } finally {
    cleanup()
    HTMLElement.prototype.getBoundingClientRect = originalBounds
    ResizeObserver.prototype.observe = originalObserve
  }
})

test('keeps measuring mounted rows after the observed row is filtered out', async () => {
  const originalBounds = HTMLElement.prototype.getBoundingClientRect
  const originalResizeObserver = globalThis.ResizeObserver
  let rowHeight = 48
  const observers: ControlledObserver[] = []
  class ControlledObserver {
    targets = new Set<Element>()
    constructor(private callback: ResizeObserverCallback) {
      observers.push(this)
    }
    observe(target: Element) {
      this.targets.add(target)
    }
    unobserve(target: Element) {
      this.targets.delete(target)
    }
    disconnect() {
      this.targets.clear()
    }
    notify() {
      this.callback([], this as unknown as ResizeObserver)
    }
  }
  globalThis.ResizeObserver = ControlledObserver as unknown as typeof ResizeObserver
  HTMLElement.prototype.getBoundingClientRect = function () {
    return this.hasAttribute('data-m7-document-row')
      ? new DOMRect(0, 0, 200, rowHeight)
      : originalBounds.call(this)
  }
  try {
    const all = Array.from({ length: 100 }, (_, index) => ({
      ...firstDocumentsPage.documents[0],
      id: `measured-${index}`,
    }))
    const [documents, setDocuments] = createSignal(all)
    render(() => (
      <VirtualDocumentList
        documents={documents()}
        selectedDocument=""
        loading={false}
        hasMore={false}
        onSelect={() => {}}
        onLoadMore={() => {}}
      />
    ))
    const space = document.querySelector<HTMLElement>('[data-slot="virtual-window-space"]')!
    await waitFor(() => expect(space.style.height).toBe('4800px'))
    const rowObserver = observers.find((observer) =>
      [...observer.targets].some((target) => target.hasAttribute('data-m7-document-row'))
    )!
    const list = screen.getByRole('listbox', { name: 'Documents' })
    list.focus()
    list.scrollTop = 2_400
    fireEvent.scroll(list)
    await waitFor(() =>
      expect(list.getAttribute('aria-activedescendant')).toBe('document-option-measured-50')
    )
    rowHeight = 96
    rowObserver.notify()
    await waitFor(() =>
      expect(list.getAttribute('aria-activedescendant')).toBe('document-option-measured-27')
    )
    expect(document.getElementById('document-option-measured-27')).toBeTruthy()
    list.scrollTop = 0
    fireEvent.scroll(list)
    rowHeight = 48
    rowObserver.notify()
    await waitFor(() =>
      expect(list.getAttribute('aria-activedescendant')).toBe('document-option-measured-4')
    )
    setDocuments(all.slice(0, 4))
    expect([...rowObserver.targets].every((target) => target.isConnected)).toBe(true)
    expect(rowObserver.targets.size).toBe(4)
    rowHeight = 60
    rowObserver.notify()
    expect(space.style.height).toBe('240px')
    cleanup()
    expect(rowObserver.targets.size).toBe(0)
  } finally {
    cleanup()
    globalThis.ResizeObserver = originalResizeObserver
    HTMLElement.prototype.getBoundingClientRect = originalBounds
  }
})

test('manual scrolling keeps the focused listbox active descendant mounted', async () => {
  const documents = Array.from({ length: 100 }, (_, index) => ({
    ...firstDocumentsPage.documents[0],
    id: `scroll-${index}`,
  }))
  let selected = ''
  render(() => (
    <VirtualDocumentList
      documents={documents}
      selectedDocument={documents[0].id}
      loading={false}
      hasMore={false}
      onSelect={(id) => (selected = id)}
      onLoadMore={() => {}}
    />
  ))
  const list = screen.getByRole('listbox', { name: 'Documents' })
  list.focus()
  list.scrollTop = 1_400
  fireEvent.scroll(list)
  await waitFor(() => expect(document.getElementById('document-option-scroll-50')).toBeTruthy())
  const activeId = list.getAttribute('aria-activedescendant')
  expect(activeId).toBe('document-option-scroll-50')
  expect(document.getElementById(activeId!)).toBeTruthy()
  expect(selected).toBe('')
  fireEvent.keyDown(list, { key: 'ArrowDown' })
  fireEvent.keyDown(list, { key: 'Enter' })
  expect(selected).toBe('scroll-51')
})

test('focusing a previously scrolled list activates a mounted option', async () => {
  const documents = Array.from({ length: 100 }, (_, index) => ({
    ...firstDocumentsPage.documents[0],
    id: `refocus-${index}`,
  }))
  render(() => (
    <VirtualDocumentList
      documents={documents}
      selectedDocument={documents[0].id}
      loading={false}
      hasMore={false}
      onSelect={() => {}}
      onLoadMore={() => {}}
    />
  ))
  const list = screen.getByRole('listbox', { name: 'Documents' })
  list.scrollTop = 1_400
  fireEvent.scroll(list)
  await waitFor(() => expect(document.getElementById('document-option-refocus-50')).toBeTruthy())
  expect(list.getAttribute('aria-activedescendant')).toBeNull()
  list.focus()
  expect(list.getAttribute('aria-activedescendant')).toBe('document-option-refocus-50')
})

test('external selection keeps the focused active option mounted', () => {
  const documents = Array.from({ length: 100 }, (_, index) => ({
    ...firstDocumentsPage.documents[0],
    id: `external-${index}`,
  }))
  const [selected, setSelected] = createSignal(documents[0].id)
  render(() => (
    <VirtualDocumentList
      documents={documents}
      selectedDocument={selected()}
      loading={false}
      hasMore={false}
      onSelect={setSelected}
      onLoadMore={() => {}}
    />
  ))
  const list = screen.getByRole('listbox', { name: 'Documents' })
  list.focus()
  setSelected('external-80')
  expect(list.getAttribute('aria-activedescendant')).toBe('document-option-external-80')
  expect(
    document.getElementById('document-option-external-80')?.getAttribute('aria-selected')
  ).toBe('true')
})

test('refreshing an unchanged selection does not pull a scrolled list back', async () => {
  const initial = Array.from({ length: 100 }, (_, index) => ({
    ...firstDocumentsPage.documents[0],
    id: `refresh-${index}`,
  }))
  const [documents, setDocuments] = createSignal(initial)
  const [selected, setSelected] = createSignal(initial[0].id)
  render(() => (
    <VirtualDocumentList
      documents={documents()}
      selectedDocument={selected()}
      loading={false}
      hasMore={false}
      onSelect={() => {}}
      onLoadMore={() => {}}
    />
  ))
  const list = screen.getByRole('listbox', { name: 'Documents' })
  list.focus()
  list.scrollTop = 1_400
  fireEvent.scroll(list)
  await waitFor(() =>
    expect(list.getAttribute('aria-activedescendant')).toBe('document-option-refresh-50')
  )
  setDocuments([...initial])
  expect(list.scrollTop).toBe(1_400)
  expect(list.getAttribute('aria-activedescendant')).toBe('document-option-refresh-50')
  setDocuments([...initial.slice(1, 81), initial[0], ...initial.slice(81)])
  expect(list.getAttribute('aria-activedescendant')).toBe('document-option-refresh-0')
  expect(document.getElementById('document-option-refresh-0')).toBeTruthy()
  list.scrollTop = 1_400
  fireEvent.scroll(list)
  await waitFor(() =>
    expect(list.getAttribute('aria-activedescendant')).not.toBe('document-option-refresh-0')
  )
  const replacement = { ...initial[0], id: 'refresh-replacement' }
  batch(() => {
    setDocuments([...initial.slice(1, 81), replacement, ...initial.slice(81)])
    setSelected(replacement.id)
  })
  expect(list.getAttribute('aria-activedescendant')).toBe('document-option-refresh-replacement')
  expect(document.getElementById('document-option-refresh-replacement')).toBeTruthy()
})

test('End and Home keep the active option mounted in a large virtualized list', () => {
  const documents = Array.from({ length: 100 }, (_, index) => ({
    ...firstDocumentsPage.documents[0],
    id: `keyboard-${index}`,
  }))
  render(() => (
    <VirtualDocumentList
      documents={documents}
      selectedDocument=""
      loading={false}
      hasMore={false}
      onSelect={() => {}}
      onLoadMore={() => {}}
    />
  ))
  const list = screen.getByRole('listbox', { name: 'Documents' })
  list.focus()
  for (const key of ['End', 'Home']) {
    fireEvent.keyDown(list, { key })
    const activeId = list.getAttribute('aria-activedescendant')
    expect(activeId).not.toBeNull()
    expect(document.getElementById(activeId!)).not.toBeNull()
    expect(document.getElementById(activeId!)?.getAttribute('role')).toBe('option')
  }
})

test('infinite scroll re-arms when a load settles without a loading transition', async () => {
  const documents = firstDocumentsPage.documents.slice(0, 2)
  let calls = 0
  let finish: (() => void) | undefined
  render(() => (
    <VirtualDocumentList
      documents={documents}
      selectedDocument=""
      loading={false}
      hasMore
      onSelect={() => {}}
      onLoadMore={() => {
        calls += 1
        // The first request is declined at once (another read was in flight),
        // so the loading flag never changes; the second stays pending.
        return calls === 1 ? Promise.resolve() : new Promise<void>((resolve) => (finish = resolve))
      }}
    />
  ))
  const list = screen.getByRole('listbox', { name: 'Documents' })
  fireEvent.scroll(list)
  expect(calls).toBe(1)
  await Promise.resolve()
  await Promise.resolve()
  fireEvent.scroll(list)
  expect(calls).toBe(2)
  // While a request is pending, further scrolling does not stack requests.
  fireEvent.scroll(list)
  expect(calls).toBe(2)
  finish!()
  await Promise.resolve()
  await Promise.resolve()
  fireEvent.scroll(list)
  expect(calls).toBe(3)
})
