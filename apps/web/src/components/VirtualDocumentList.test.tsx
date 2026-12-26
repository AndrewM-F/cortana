import { createSignal, flush } from 'solid-js'
import { afterEach, expect, jest, test } from 'bun:test'
import { cleanup, fireEvent, render, screen, waitFor } from '../test/render'
import { VirtualDocumentList } from './VirtualDocumentList'
import { firstDocumentsPage } from '../test/fixtures'

afterEach(cleanup)

/** The mounted option for a document; option ids belong to the listbox. */
const optionFor = (id: string) =>
  document.querySelector<HTMLElement>(`[role="option"][data-m7-document-row="${id}"]`)

/** The document the focused list's aria-activedescendant names, if that option is mounted. */
function activeDocument(list: HTMLElement) {
  const id = list.getAttribute('aria-activedescendant')
  return id ? (document.getElementById(id)?.getAttribute('data-m7-document-row') ?? null) : null
}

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
  flush()
  fireEvent.keyDown(list, { key: 'ArrowDown' })
  const options = screen.getAllByRole('option')
  expect(list.getAttribute('aria-activedescendant')).toBe(options[1].id)
  // The listbox marks the keyboard cursor as highlighted, and only the open
  // document as selected.
  expect(options[1].hasAttribute('data-highlighted')).toBe(true)
  expect(options[0].hasAttribute('data-highlighted')).toBe(false)
  expect(options[0].getAttribute('aria-selected')).toBe('true')
  expect(options[1].getAttribute('aria-selected')).toBe('false')
  expect(opened).toBe('')
  fireEvent.keyDown(list, { key: 'Enter' })
  expect(opened).toBe(documents[1].id)
})

test('a pointer sweep warms only the last row and unmount cancels a pending read', () => {
  jest.useFakeTimers()
  try {
    const documents = firstDocumentsPage.documents
    const warmed: string[] = []
    const view = render(() => (
      <VirtualDocumentList
        documents={documents}
        selectedDocument=""
        loading={false}
        hasMore={false}
        onSelect={() => {}}
        onPrefetch={(id) => warmed.push(id)}
        onLoadMore={() => {}}
      />
    ))
    const [first, second] = screen.getAllByRole('option')
    fireEvent.mouseEnter(first)
    fireEvent.mouseEnter(second)
    expect(warmed).toEqual([])
    jest.advanceTimersByTime(200)
    expect(warmed).toEqual([documents[1].id])

    fireEvent.mouseEnter(first)
    view.unmount()
    jest.advanceTimersByTime(200)
    expect(warmed).toEqual([documents[1].id])
  } finally {
    jest.useRealTimers()
  }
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
    flush()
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
    flush()
    list.scrollTop = 2_400
    fireEvent.scroll(list)
    await waitFor(() => expect(activeDocument(list)).toBe('measured-50'))
    rowHeight = 96
    rowObserver.notify()
    await waitFor(() => expect(activeDocument(list)).toBe('measured-27'))
    expect(optionFor('measured-27')).toBeTruthy()
    list.scrollTop = 0
    fireEvent.scroll(list)
    rowHeight = 48
    rowObserver.notify()
    await waitFor(() => expect(activeDocument(list)).toBe('measured-4'))
    setDocuments(all.slice(0, 4))
    flush()
    expect([...rowObserver.targets].every((target) => target.isConnected)).toBe(true)
    expect(rowObserver.targets.size).toBe(4)
    rowHeight = 60
    rowObserver.notify()
    flush()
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
  flush()
  list.scrollTop = 1_400
  fireEvent.scroll(list)
  await waitFor(() => expect(optionFor('scroll-50')).toBeTruthy())
  expect(activeDocument(list)).toBe('scroll-50')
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
  await waitFor(() => expect(optionFor('refocus-50')).toBeTruthy())
  expect(list.getAttribute('aria-activedescendant')).toBeNull()
  list.focus()
  flush()
  expect(activeDocument(list)).toBe('refocus-50')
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
  flush()
  setSelected('external-80')
  flush()
  expect(activeDocument(list)).toBe('external-80')
  expect(optionFor('external-80')?.getAttribute('aria-selected')).toBe('true')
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
  flush()
  list.scrollTop = 1_400
  fireEvent.scroll(list)
  await waitFor(() => expect(activeDocument(list)).toBe('refresh-50'))
  setDocuments([...initial])
  flush()
  expect(list.scrollTop).toBe(1_400)
  expect(activeDocument(list)).toBe('refresh-50')
  setDocuments([...initial.slice(1, 81), initial[0], ...initial.slice(81)])
  flush()
  expect(activeDocument(list)).toBe('refresh-0')
  expect(optionFor('refresh-0')).toBeTruthy()
  list.scrollTop = 1_400
  fireEvent.scroll(list)
  await waitFor(() => expect(activeDocument(list)).not.toBe('refresh-0'))
  const replacement = { ...initial[0], id: 'refresh-replacement' }
  // Both writes land in one flush, as one update.
  setDocuments([...initial.slice(1, 81), replacement, ...initial.slice(81)])
  setSelected(replacement.id)
  flush()
  expect(activeDocument(list)).toBe('refresh-replacement')
  expect(optionFor('refresh-replacement')).toBeTruthy()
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
  flush()
  for (const key of ['End', 'Home']) {
    fireEvent.keyDown(list, { key })
    const activeId = list.getAttribute('aria-activedescendant')
    expect(activeId).not.toBeNull()
    expect(document.getElementById(activeId!)).not.toBeNull()
    expect(document.getElementById(activeId!)?.getAttribute('role')).toBe('option')
  }
})

test('scrolling rebinds the mounted rows instead of building new ones', async () => {
  const documents = Array.from({ length: 100 }, (_, index) => ({
    ...firstDocumentsPage.documents[0],
    id: `recycled-${index}`,
    title: `Recycled ${index}`,
  }))
  const opened: string[] = []
  render(() => (
    <VirtualDocumentList
      documents={documents}
      selectedDocument=""
      loading={false}
      hasMore={false}
      onSelect={(id) => opened.push(id)}
      onLoadMore={() => {}}
    />
  ))
  const list = screen.getByRole('listbox', { name: 'Documents' })
  list.scrollTop = 700
  fireEvent.scroll(list)
  await waitFor(() => expect(optionFor('recycled-25')).toBeTruthy())
  const mounted = new Set(screen.getAllByRole('option'))
  list.scrollTop = 1_400
  fireEvent.scroll(list)
  await waitFor(() => expect(optionFor('recycled-50')).toBeTruthy())
  const rows = screen.getAllByRole('option')
  expect(rows).toHaveLength(mounted.size)
  expect(rows.every((row) => mounted.has(row))).toBe(true)
  // Each rebound row carries its new document in DOM order, and acts on it.
  const ids = rows.map((row) =>
    Number(row.getAttribute('data-m7-document-row')!.replace('recycled-', ''))
  )
  expect(ids).toEqual(ids.map((_, offset) => ids[0] + offset))
  const row = optionFor('recycled-50')!
  expect(row.textContent).toContain('Recycled 50')
  fireEvent.click(row)
  expect(opened).toEqual(['recycled-50'])
})

test('scrolling leaves the rows that stay visible in place and focused', async () => {
  const documents = Array.from({ length: 100 }, (_, index) => ({
    ...firstDocumentsPage.documents[0],
    id: `kept-${index}`,
    title: `Kept ${index}`,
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
  list.scrollTop = 700
  fireEvent.scroll(list)
  await waitFor(() => expect(optionFor('kept-30')).toBeTruthy())
  const visible = screen.getAllByRole('option')
  const focused = visible[visible.length - 3]
  const focusedId = focused.id
  focused.focus()
  flush()
  const before = screen.getAllByRole('option').map((row) => row.id)
  const moved: Node[] = []
  const observer = new MutationObserver((records) => {
    for (const record of records) moved.push(...record.removedNodes)
  })
  let item: HTMLElement = focused
  while (item.parentElement!.childElementCount < 2) item = item.parentElement!
  observer.observe(item.parentElement!, { childList: true })
  list.scrollTop = 840
  fireEvent.scroll(list)
  await waitFor(() => expect(optionFor('kept-24')).toBeNull())
  observer.disconnect()
  const after = new Set(screen.getAllByRole('option').map((row) => row.id))
  const left = before.filter((id) => !after.has(id)).length
  expect(moved).toHaveLength(left)
  expect(moved.some((node) => node.contains(focused))).toBe(false)
  expect(document.getElementById(focusedId)).toBe(focused)
  expect(document.activeElement).toBe(focused)
})

test('rows added after the first measurement are sized by the observer, not a forced read', async () => {
  const originalBounds = HTMLElement.prototype.getBoundingClientRect
  let rowReads = 0
  HTMLElement.prototype.getBoundingClientRect = function () {
    if (!this.hasAttribute('data-m7-document-row')) return originalBounds.call(this)
    rowReads += 1
    return new DOMRect(0, 0, 200, 28)
  }
  try {
    const documents = Array.from({ length: 100 }, (_, index) => ({
      ...firstDocumentsPage.documents[0],
      id: `observed-${index}`,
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
    await waitFor(() => expect(rowReads).toBeGreaterThan(0))
    const before = screen.getAllByRole('option').length
    rowReads = 0
    // Scrolling off the top grows the window by its leading overscan rows.
    const list = screen.getByRole('listbox', { name: 'Documents' })
    list.scrollTop = 1_400
    fireEvent.scroll(list)
    await waitFor(() => expect(screen.getAllByRole('option').length).toBeGreaterThan(before))
    await Promise.resolve()
    expect(rowReads).toBe(0)
  } finally {
    cleanup()
    HTMLElement.prototype.getBoundingClientRect = originalBounds
  }
})

const documentsWithIds = (ids: string[]) =>
  ids.map((id) => ({ ...firstDocumentsPage.documents[0], id, title: id }))

test('the keyboard cursor follows the selected document when the list changes around it', () => {
  const make = documentsWithIds
  const [documents, setDocuments] = createSignal(make(['a', 'b', 'c']))
  render(() => (
    <VirtualDocumentList
      documents={documents()}
      selectedDocument="b"
      loading={false}
      hasMore={false}
      onSelect={() => {}}
      onLoadMore={() => {}}
    />
  ))
  const list = screen.getByRole('listbox', { name: 'Documents' })
  list.focus()
  flush()
  expect(activeDocument(list)).toBe('b')
  // An appended page keeps the selected row where it was.
  setDocuments(make(['a', 'b', 'c', 'd']))
  flush()
  expect(activeDocument(list)).toBe('b')
  // A reordered list moves the cursor to the selected row's new place.
  setDocuments(make(['d', 'c', 'a', 'b']))
  flush()
  expect(activeDocument(list)).toBe('b')
  setDocuments(make(['x', 'y']))
  flush()
  expect(activeDocument(list)).toBe('x')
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

test('pressing the open document again reopens it, and only it is current', () => {
  const documents = firstDocumentsPage.documents.slice(0, 2)
  const opened: string[] = []
  render(() => (
    <VirtualDocumentList
      documents={documents}
      selectedDocument={documents[0].id}
      loading
      hasMore={false}
      onSelect={(id) => opened.push(id)}
      onLoadMore={() => {}}
    />
  ))
  const list = screen.getByRole('listbox', { name: 'Documents' })
  expect(list.getAttribute('aria-busy')).toBe('true')
  const [open, other] = screen.getAllByRole('option')
  expect(open.getAttribute('aria-current')).toBe('true')
  expect(other.hasAttribute('aria-current')).toBe(false)
  fireEvent.click(open)
  list.focus()
  flush()
  fireEvent.keyDown(list, { key: 'Enter' })
  expect(opened).toEqual([documents[0].id, documents[0].id])
  // Browsing does not move the current document.
  fireEvent.keyDown(list, { key: 'ArrowDown' })
  expect(other.hasAttribute('aria-current')).toBe(false)
})

test('pixel scrolling only reslices the documents when the virtual window moves', async () => {
  let slices = 0
  const all = Array.from({ length: 100 }, (_, index) => ({
    ...firstDocumentsPage.documents[0],
    id: `pixel-${index}`,
  }))
  const documents = new Proxy(all, {
    get(target, key, receiver) {
      if (key === 'slice') slices++
      return Reflect.get(target, key, receiver)
    },
  })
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
  const scroll = async (top: number) => {
    list.scrollTop = top
    fireEvent.scroll(list)
    await new Promise((resolve) => window.requestAnimationFrame(resolve))
    flush()
  }
  await scroll(1)
  const initial = slices
  await scroll(2)
  expect(slices).toBe(initial)
  await scroll(700)
  expect(slices).toBeGreaterThan(initial)
  expect(optionFor('pixel-25')).toBeTruthy()
  expect(optionFor('pixel-0')).toBeNull()
})
