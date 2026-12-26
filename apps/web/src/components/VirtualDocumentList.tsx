import { VirtualWindow } from '@adea-ai/ui/components/layout/virtual-window'
import { FileText } from '@lucide/solid'
import {
  type Accessor,
  type Setter,
  createEffect,
  createMemo,
  createRoot,
  createSignal,
  For,
  getOwner,
  onCleanup,
  onSettled,
  runWithOwner,
  untrack,
} from 'solid-js'

import type { BrainDocumentSummary } from '../types'
import { virtualRange } from '../virtualization'
import { createMeasuredRows } from '../lib/measuredRows'
import { ListRow, type ListRowProps } from '@adea-ai/ui/components/composites/list-row'
import { Listbox, ListboxItem, createListboxController } from '@adea-ai/ui/components/ui/listbox'
import { ScrollArea } from '@adea-ai/ui/components/ui/scroll-area'
import { forwardRef } from '@adea-ai/ui/lib/refs'

const DEFAULT_ROW_HEIGHT = 28

/**
 * ListRow names its open tooltip in the row's `aria-describedby`; the tip is
 * open while that element carries ui-sdk's `data-open`.
 */
function tooltipOpen(row: HTMLElement) {
  const ids = row.getAttribute('aria-describedby')?.split(/\s+/) ?? []
  return ids.some((id) => id && document.getElementById(id)?.hasAttribute('data-open'))
}

type RowBinding = { document: BrainDocumentSummary; index: Accessor<number> }
type PooledRow = {
  /** The row's own wrapper: the option plus its on-demand tooltip parts. */
  holder: HTMLElement
  /** The option element, measured for the window's row height. */
  node: HTMLElement
  bind: Setter<RowBinding>
  dispose: () => void
}

export function VirtualDocumentList(props: {
  documents: BrainDocumentSummary[]
  scope?: string
  selectedDocument: string
  loading: boolean
  hasMore: boolean
  onSelect: (id: string) => void
  onPrefetch?: (id: string) => void
  /** May return the load's promise; the scroll trigger re-arms once it settles. */
  onLoadMore: () => void | Promise<void>
}) {
  let viewportRef: HTMLDivElement | undefined
  const listbox = createListboxController<string>()
  const [rowHeight, setRowHeight] = createSignal(DEFAULT_ROW_HEIGHT)
  const rows = createMeasuredRows<HTMLElement>(setRowHeight)
  let loadRequested = false
  let pendingScrollTop = 0
  let scrollFrame: number | null = null
  let prefetchTimer: number | null = null
  const [scrollTop, setScrollTop] = createSignal(0)
  const [viewportHeight, setViewportHeight] = createSignal(240)
  // A filter can replace a populated list without an empty frame. Reset on
  // the applied scope change, keeping the offset for appends and refreshes.
  const populatedScope = createMemo(() => (props.documents.length ? props.scope : null))
  createEffect(populatedScope, () => {
    pendingScrollTop = 0
    setScrollTop(0)
    if (viewportRef) viewportRef.scrollTop = 0
  })
  // Every document as listbox data, so Home, End, Page keys and typeahead
  // reach the rows the window has not mounted.
  const items = createMemo(() =>
    props.documents.map((document) => ({ value: document.id, label: document.title }))
  )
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
  // The list has focus while the keyboard drives it; the highlighted option
  // then draws as the current row instead of the selected one.
  const [keyboardFocused, setKeyboardFocused] = createSignal(false)
  // The highlighted option's index, mirrored from the listbox's `onHighlight`.
  const [activeIndex, setActiveIndex] = createSignal(0)

  // Pixel scrolling often leaves the same window in place. Keep the row
  // pool and option indices untouched until the range or its geometry changes.
  const range = createMemo(
    () => virtualRange(props.documents.length, scrollTop(), viewportHeight(), rowHeight()),
    {
      equals: (previous, next) =>
        previous.start === next.start &&
        previous.end === next.end &&
        previous.offsetTop === next.offsetTop &&
        previous.totalHeight === next.totalHeight,
    }
  )

  /** Moves the listbox highlight to a row, as code rather than a key. */
  function highlightIndex(index: number) {
    const document = props.documents[index]
    if (!document) return
    setActiveIndex(index)
    listbox.highlight(document.id)
  }

  // Keep the keyboard cursor aligned with the external selection.
  createEffect(
    () => [props.selectedDocument, selectedIndex()] as const,
    ([, index]) => {
      // Focus and geometry are read as they are when the selection moves; they
      // are not reasons to move the cursor again, so they stay out of the compute.
      untrack(() => {
        if (!keyboardFocused()) return setActiveIndex(index)
        scrollIndexIntoView(index)
        highlightIndex(index)
      })
    }
  )

  onSettled(() => {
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
    return () => {
      observer.disconnect()
      if (scrollFrame !== null) window.cancelAnimationFrame(scrollFrame)
      if (prefetchTimer !== null) window.clearTimeout(prefetchTimer)
    }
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

  function scrollIndexIntoView(next: number) {
    const viewport = viewportRef!
    if (!viewport) return
    const top = next * rowHeight()
    const height = viewport.clientHeight || viewportHeight()
    if (top < viewport.scrollTop) viewport.scrollTop = top
    else if (top + rowHeight() > viewport.scrollTop + height) {
      viewport.scrollTop = top + rowHeight() - height
    }
    // The highlighted option must mount in the same update; waiting for a
    // scroll event leaves aria-activedescendant pointing away from the
    // rendered window until the next animation frame.
    setScrollTop(viewport.scrollTop)
  }

  function clampActiveToViewport(viewport: {
    top: number
    height: number
    row: number
    length: number
  }) {
    const { top, height, row, length } = viewport
    if (!length) return
    const first = Math.min(length - 1, Math.floor(Math.max(0, top) / row))
    const last = Math.min(
      length - 1,
      Math.max(first, Math.ceil((Math.max(0, top) + height) / row) - 1)
    )
    const current = untrack(activeIndex)
    const next = Math.max(first, Math.min(last, current))
    // The listbox may still hold another option (focus re-entering it brings
    // back the one it remembered), so it is told even when the index is unchanged.
    if (next !== current || listbox.getHighlighted() !== props.documents[next]?.id) {
      highlightIndex(next)
    }
  }

  function keepActiveInViewport(top: number) {
    clampActiveToViewport({
      top,
      height: viewportRef?.clientHeight || viewportHeight(),
      row: rowHeight(),
      length: props.documents.length,
    })
  }

  // While the list has keyboard focus, the highlight stays inside the
  // viewport as it scrolls, as rows are measured to a new height, and as the
  // list changes length, so aria-activedescendant always names a mounted row.
  createEffect(
    () =>
      keyboardFocused()
        ? {
            top: scrollTop(),
            height: viewportRef?.clientHeight || viewportHeight(),
            row: rowHeight(),
            length: props.documents.length,
          }
        : null,
    (viewport) => {
      if (viewport) clampActiveToViewport(viewport)
    }
  )

  // The listbox's selection is the open document. Pressing that row again
  // reopens it (the owner switches back to the document view), so the list
  // is deselectable and a change to nothing is read as that press.
  function choose(value: string | null) {
    const id = value ?? props.selectedDocument
    if (id) props.onSelect(id)
  }

  // Rows are pooled, inside the listbox so each option finds it. The list
  // stays keyed by document, so a scroll step only removes the rows that left
  // the window and inserts the ones that entered, but a row that leaves is
  // kept and rebound to the next document that enters instead of being
  // disposed while a new row, tooltip and icon are built. Each pooled row sits
  // in a fresh wrapper per document so the list diff never sees a row move and
  // leaves the rows that stay in place alone.
  function DocumentRows() {
    const owner = getOwner()
    const idleRows: PooledRow[] = []
    let unmounted = false
    onCleanup(() => {
      unmounted = true
      for (const row of idleRows.splice(0)) row.dispose()
    })
    // Each pooled row is its own root under the list, so it outlives the
    // window slot that first showed it and is disposed with the list.
    const buildRow = (binding: RowBinding) =>
      runWithOwner(owner, () =>
        createRoot((dispose) => {
          // A pooled row is rebound while the list maps the window, inside the
          // list's own render: this signal is the pool's internal state,
          // written there on purpose.
          const [row, bind] = createSignal(binding, { ownedWrite: true })
          const document = () => row().document
          const index = () => row().index()
          const id = () => document().id
          let node!: HTMLElement
          // The option draws as a ListRow; ListboxItem lays the option's role,
          // ARIA, id and press handling onto it. The row stays a `div`: the
          // list keeps focus, so an option is never a button of its own.
          const Row = (part: ListRowProps<'div'>) => (
            <ListRow
              {...part}
              as="div"
              // A ui-sdk part hands its ref over as an array when the item has one.
              ref={(element: HTMLElement) => forwardRef(() => part.ref, element)}
              selected={
                keyboardFocused() ? activeIndex() === index() : props.selectedDocument === id()
              }
              aria-current={props.selectedDocument === id() ? 'true' : undefined}
              dense
              leading={<FileText aria-hidden="true" />}
              trailing={<span class="max-w-16 truncate text-xs">{document().source}</span>}
              tooltip={`Open ${document().title} from ${document().source}`}
              // Names the row's document for the app's selectors; the option's
              // own id belongs to the listbox.
              data-m7-document-row={id()}
            />
          )
          // The row renders into its own wrapper, so its parts (the option and
          // the tooltip it builds on demand) stay rendered and reactive while
          // the row waits in the pool; Solid 2 does not update a tree nothing
          // renders.
          const holder = (
            <span class="contents">
              <ListboxItem
                as={Row}
                ref={(el: HTMLElement) => (node = el)}
                value={id()}
                label={document().title}
                index={index()}
                onMouseEnter={() => scheduleHoverPrefetch(id())}
                onFocus={() => setActiveIndex(index())}
              >
                {document().title}
              </ListboxItem>
            </span>
          ) as HTMLElement
          return { holder, node, bind, dispose }
        })
      )
    // The row each window slot shows, by document id.
    const shownRows = new Map<string, PooledRow>()
    function releaseRow(id: string, row: PooledRow) {
      shownRows.delete(id)
      rows.unregister(row.node)
      // A row whose tooltip is open is not reused: the tip would follow it.
      if (unmounted || tooltipOpen(row.node)) row.dispose()
      else idleRows.push(row)
    }
    function acquireRow(document: BrainDocumentSummary, index: Accessor<number>) {
      const binding = { document, index }
      // A new object for a document already shown replaces that document's row.
      const previous = shownRows.get(document.id)
      if (previous) releaseRow(document.id, previous)
      let row = idleRows.shift()
      if (row) row.bind(binding)
      else row = buildRow(binding)
      const pooled = row
      shownRows.set(document.id, pooled)
      rows.register(pooled.node)
      // Usually released already by windowDocuments; this covers the list
      // itself going away.
      onCleanup(() => {
        if (shownRows.get(document.id) === pooled) releaseRow(document.id, pooled)
      })
      return pooled.holder
    }
    // <For> maps the documents that entered the window before it disposes the
    // ones that left, so rows are returned to the pool here, as the window
    // moves, for the entering documents to take. The pool is plain
    // bookkeeping, not reactive state.
    const windowDocuments = createMemo(() => {
      const visible = range()
      const slice = props.documents.slice(visible.start, visible.end)
      const ids = new Set(slice.map((document) => document.id))
      for (const [id, row] of shownRows) if (!ids.has(id)) releaseRow(id, row)
      return slice
    })

    return (
      <VirtualWindow totalSize={range().totalHeight} offset={range().offsetTop}>
        <For each={windowDocuments()}>
          {(document, offset) => (
            <div class="contents">{acquireRow(document, () => range().start + offset())}</div>
          )}
        </For>
      </VirtualWindow>
    )
  }

  return (
    <Listbox
      controller={listbox}
      aria-label="Documents"
      aria-busy={props.loading ? 'true' : undefined}
      value={props.selectedDocument || null}
      onValueChange={choose}
      // Arrow keys browse; Enter, Space or a press opens the document.
      activation="manual"
      deselectable
      loop={false}
      // Focus stays on the scroller, which names the highlighted option with
      // aria-activedescendant; only the window's rows are mounted, so the
      // listbox gets every document as data and this list does the scrolling.
      virtualFocus
      items={items()}
      keepInView={false}
      onHighlight={(value, { index, event }) => {
        if (value === null || index < 0) return
        setActiveIndex(index)
        // The pointer only highlights a row it is over; its hover prefetch is
        // the row's own, debounced.
        if (!(event instanceof KeyboardEvent)) return
        // Keyboard focus is a strong open intent; warm the detail cache so
        // the Enter press paints immediately.
        props.onPrefetch?.(value)
        scrollIndexIntoView(index)
      }}
      onFocus={() => {
        setKeyboardFocused(true)
        keepActiveInViewport(viewportRef?.scrollTop ?? 0)
      }}
      onBlur={() => setKeyboardFocused(false)}
      onScroll={(event: Event & { currentTarget: HTMLDivElement }) => {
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
      // The listbox is the scroller itself: one element takes focus, scrolls
      // and names the highlighted option. It keeps the scroller's look (its
      // inset focus ring, block layout for the virtual window) rather than the
      // listbox's stacked-row classes.
      render={(part: Record<string, unknown>) => (
        <ScrollArea
          {...part}
          ref={(el: HTMLDivElement) => {
            viewportRef = el
            forwardRef(() => part['ref'], el)
          }}
          orientation="both"
          class="min-h-25 flex-1"
        />
      )}
    >
      <DocumentRows />
    </Listbox>
  )
}
