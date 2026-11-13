import { VirtualWindow } from '@adea-ai/ui/components/layout/virtual-window'
import { FileText } from 'lucide-solid'
import {
  type Accessor,
  type Setter,
  createComputed,
  createEffect,
  createMemo,
  createRoot,
  createSignal,
  For,
  getOwner,
  on,
  onCleanup,
  onMount,
} from 'solid-js'

import type { BrainDocumentSummary } from '../types'
import { virtualRange } from '../virtualization'
import { createMeasuredRows } from '../lib/measuredRows'
import { ListRow } from '@adea-ai/ui/components/composites/list-row'
import { ScrollArea } from '@adea-ai/ui/components/ui/scroll-area'

const DEFAULT_ROW_HEIGHT = 28

type RowBinding = { document: BrainDocumentSummary; index: Accessor<number> }
type PooledRow = { node: HTMLButtonElement; bind: Setter<RowBinding>; dispose: () => void }

export function VirtualDocumentList(props: {
  documents: BrainDocumentSummary[]
  selectedDocument: string
  loading: boolean
  hasMore: boolean
  onSelect: (id: string) => void
  onPrefetch?: (id: string) => void
  /** May return the load's promise; the scroll trigger re-arms once it settles. */
  onLoadMore: () => void | Promise<void>
}) {
  let viewportRef: HTMLDivElement | undefined
  const [rowHeight, setRowHeight] = createSignal(DEFAULT_ROW_HEIGHT)
  const rows = createMeasuredRows<HTMLButtonElement>(setRowHeight)
  let loadRequested = false
  let pendingScrollTop = 0
  let scrollFrame: number | null = null
  let prefetchTimer: number | null = null
  const [scrollTop, setScrollTop] = createSignal(0)
  const [viewportHeight, setViewportHeight] = createSignal(240)
  // The panel keeps the list mounted while a scope has no rows; the next
  // scope's rows start from the top, as a freshly mounted list did.
  createComputed(() => {
    if (props.documents.length > 0) return
    pendingScrollTop = 0
    setScrollTop(0)
    if (viewportRef) viewportRef.scrollTop = 0
  })
  // A page append or a revalidation keeps the selected row where it was, so
  // check the last index before scanning the whole list again.
  let selectedHint = -1
  const selectedIndex = createMemo(() => {
    const id = props.selectedDocument
    const documents = props.documents
    if (!id) return 0
    if (documents[selectedHint]?.id !== id) {
      selectedHint = documents.findIndex((document) => document.id === id)
    }
    return Math.max(0, selectedHint)
  })
  const [keyboardFocused, setKeyboardFocused] = createSignal(false)
  const [activeIndex, setActiveIndex] = createSignal(0)

  const range = createMemo(() =>
    virtualRange(props.documents.length, scrollTop(), viewportHeight(), rowHeight())
  )
  const activeDocument = createMemo(() => {
    const index = activeIndex()
    const visible = range()
    return index >= visible.start && index < visible.end ? props.documents[index] : undefined
  })

  // Keep the keyboard cursor aligned with the external selection.
  createComputed(
    on([() => props.selectedDocument, selectedIndex], ([, index]) => {
      setActiveIndex(index)
      if (keyboardFocused()) scrollIndexIntoView(index)
    })
  )

  onMount(() => {
    const observer = new ResizeObserver(([entry]) => {
      const height = entry?.contentRect.height ?? 0
      // A hidden view reports 0: keep the last window so the mounted rows
      // survive, and restore the scroll offset the browser dropped once the
      // list is shown again.
      if (height <= 0) return
      setViewportHeight(height)
      if (viewportRef && viewportRef.scrollTop !== scrollTop()) viewportRef.scrollTop = scrollTop()
    })
    observer.observe(viewportRef!)
    onCleanup(() => {
      observer.disconnect()
      if (scrollFrame !== null) window.cancelAnimationFrame(scrollFrame)
      if (prefetchTimer !== null) window.clearTimeout(prefetchTimer)
    })
  })

  // Hover is a weaker open-intent signal than a click or arrow key, so the
  // detail prefetch waits out a fast mouse sweep instead of fetching every
  // row the pointer crosses.
  function scheduleHoverPrefetch(id: string) {
    if (prefetchTimer !== null) window.clearTimeout(prefetchTimer)
    prefetchTimer = window.setTimeout(() => {
      prefetchTimer = null
      props.onPrefetch?.(id)
    }, 90)
  }

  function focusIndex(index: number) {
    if (!props.documents.length) return
    const next = Math.max(0, Math.min(props.documents.length - 1, index))
    setActiveIndex(next)
    // Keyboard focus is a strong open intent; warm the detail cache so the
    // Enter press paints immediately.
    props.onPrefetch?.(props.documents[next].id)
    scrollIndexIntoView(next)
  }

  function scrollIndexIntoView(next: number) {
    const viewport = viewportRef!
    if (!viewport) return
    const top = next * rowHeight()
    const height = viewport.clientHeight || viewportHeight()
    if (top < viewport.scrollTop) viewport.scrollTop = top
    else if (top + rowHeight() > viewport.scrollTop + height) {
      viewport.scrollTop = top + rowHeight() - height
    }
    // Keyboard navigation must mount the active option in the same update;
    // waiting for a scroll event leaves aria-activedescendant pointing away
    // from the rendered window until the next animation frame.
    setScrollTop(viewport.scrollTop)
  }

  function keepActiveInViewport(top: number) {
    if (!props.documents.length) return
    const height = viewportRef?.clientHeight || viewportHeight()
    const first = Math.min(props.documents.length - 1, Math.floor(Math.max(0, top) / rowHeight()))
    const last = Math.min(
      props.documents.length - 1,
      Math.max(first, Math.ceil((Math.max(0, top) + height) / rowHeight()) - 1)
    )
    setActiveIndex((current) => Math.max(first, Math.min(last, current)))
  }

  createEffect(() => {
    if (keyboardFocused()) keepActiveInViewport(scrollTop())
  })

  function handleKeyDown(event: KeyboardEvent) {
    if (!props.documents.length) return
    if (event.key === 'ArrowDown') focusIndex(activeIndex() + 1)
    else if (event.key === 'ArrowUp') focusIndex(activeIndex() - 1)
    else if (event.key === 'Home') focusIndex(0)
    else if (event.key === 'End') focusIndex(props.documents.length - 1)
    else if (event.key === 'Enter') props.onSelect(props.documents[activeIndex()].id)
    else return
    event.preventDefault()
  }

  // Rows are pooled. The list stays keyed by document, so a scroll step only
  // removes the rows that left the window and inserts the ones that entered,
  // but a row that leaves is kept and rebound to the next document that
  // enters instead of being disposed while a new row, tooltip and icon are
  // built. Each pooled row sits in a fresh wrapper per document so the list
  // diff never sees a row move and leaves the rows that stay in place alone.
  const owner = getOwner()
  const idleRows: PooledRow[] = []
  let unmounted = false
  onCleanup(() => {
    unmounted = true
    for (const row of idleRows.splice(0)) row.dispose()
  })
  const buildRow = (binding: RowBinding) =>
    createRoot((dispose) => {
      const [row, bind] = createSignal(binding)
      const document = () => row().document
      const index = () => row().index()
      const id = () => document().id
      let node!: HTMLButtonElement
      void (
        <ListRow
          as="button"
          type="button"
          ref={(el: HTMLButtonElement) => (node = el)}
          id={`document-option-${id()}`}
          role="option"
          tabIndex={-1}
          aria-selected={props.selectedDocument === id()}
          selected={keyboardFocused() ? activeIndex() === index() : props.selectedDocument === id()}
          aria-current={props.selectedDocument === id() ? 'true' : undefined}
          dense
          leading={<FileText aria-hidden="true" />}
          trailing={<span class="max-w-16 truncate text-xs">{document().source}</span>}
          class="w-full text-left"
          onMouseEnter={() => {
            setActiveIndex(index())
            scheduleHoverPrefetch(id())
          }}
          onFocus={() => setActiveIndex(index())}
          onClick={() => props.onSelect(id())}
          tooltip={`Open ${document().title} from ${document().source}`}
          data-m7-document-row=""
        >
          {document().title}
        </ListRow>
      )
      return { node, bind, dispose }
    }, owner)
  function acquireRow(document: BrainDocumentSummary, index: Accessor<number>) {
    const binding = { document, index }
    let row = idleRows.shift()
    if (row) row.bind(binding)
    else row = buildRow(binding)
    const pooled = row
    rows.register(pooled.node)
    onCleanup(() => {
      rows.unregister(pooled.node)
      // A row whose tooltip is open is not reused: the tip would follow it.
      if (unmounted || pooled.node.hasAttribute('data-expanded')) pooled.dispose()
      else idleRows.push(pooled)
    })
    return pooled.node
  }

  return (
    <ScrollArea
      ref={(el) => (viewportRef = el)}
      orientation="both"
      class="min-h-25 flex-1"
      role="listbox"
      aria-label="Documents"
      aria-busy={props.loading}
      aria-activedescendant={
        activeDocument() ? `document-option-${activeDocument()!.id}` : undefined
      }
      tabIndex={0}
      onKeyDown={handleKeyDown}
      onFocus={() => {
        setKeyboardFocused(true)
        keepActiveInViewport(viewportRef?.scrollTop ?? 0)
      }}
      onBlur={() => setKeyboardFocused(false)}
      onScroll={(event) => {
        const viewport = event.currentTarget
        // Trackpad and touch scrolling can fire at 120Hz+; coalesce each
        // burst into one reactive range recompute per frame.
        pendingScrollTop = viewport.scrollTop
        if (scrollFrame === null) {
          scrollFrame = window.requestAnimationFrame(() => {
            scrollFrame = null
            setScrollTop(pendingScrollTop)
            if (keyboardFocused()) keepActiveInViewport(pendingScrollTop)
          })
        }
        if (
          props.hasMore &&
          !props.loading &&
          !loadRequested &&
          viewport.scrollTop + viewport.clientHeight >= viewport.scrollHeight - rowHeight() * 4
        ) {
          // Re-arm when the request settles, including a request the owner
          // declined because another read was in flight: waiting for a
          // loading transition that never comes would stall the list.
          loadRequested = true
          const release = () => {
            loadRequested = false
          }
          void Promise.resolve(props.onLoadMore()).then(release, release)
        }
      }}
    >
      <VirtualWindow totalSize={range().totalHeight} offset={range().offsetTop}>
        <For each={props.documents.slice(range().start, range().end)}>
          {(document, offset) => (
            <div class="contents">{acquireRow(document, () => range().start + offset())}</div>
          )}
        </For>
      </VirtualWindow>
    </ScrollArea>
  )
}
