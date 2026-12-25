import { errorMessage } from '../lib/errorMessage'
import { ListRow } from '@adea-ai/ui/components/composites/list-row'
import { Tooltip, TooltipContent, TooltipTrigger } from '@adea-ai/ui/components/ui/tooltip'
import { VirtualWindow } from '@adea-ai/ui/components/layout/virtual-window'
import {
  Accordion,
  AccordionItem,
  AccordionTrigger,
  AccordionContent,
} from '@adea-ai/ui/components/ui/accordion'
import { Pause, Play, RefreshCw, Search, ShieldCheck } from '@lucide/solid'
import {
  createEffect,
  createMemo,
  createSignal,
  For,
  onCleanup,
  onSettled,
  Show,
  untrack,
} from 'solid-js'

import {
  actOnMemoryCandidate,
  classifyMemoryCandidate,
  forgetCanonicalMemory,
  getMemoryConsolidationState,
  listCanonicalMemories,
  listDerivedMemories,
  listMemoryCandidates,
  setMemoryConsolidationPaused,
  type MemoryCandidateAction,
} from '../api/memoryApi'
import type {
  AgentMemory,
  CanonicalMemoryPage,
  DerivedMemoryResponse,
  MemoryCandidate,
  MemoryCandidateActionResult,
  MemoryCandidateClassification,
  MemoryReviewPolicy,
} from '../types'
import { virtualRange } from '../virtualization'
import { createMeasuredRows } from '../lib/measuredRows'
import { StatusChip, type StatusTone } from '@adea-ai/ui/components/ui/status-chip'
import { ActionButton as MemoryButton } from '@adea-ai/ui/components/composites/action-button'
import { Card, CardContent, CardHeader } from '@adea-ai/ui/components/ui/card'
import { CodeBlock } from '@adea-ai/ui/components/ui/code-block'
import { FieldGroup, FieldSet, FormField, NumberField } from '@adea-ai/ui/components/ui/field'
import {
  ItemDescription,
  ItemGroup,
  ItemGroupEntry,
  ItemTitle,
} from '@adea-ai/ui/components/ui/item'
import { ScrollArea } from '@adea-ai/ui/components/ui/scroll-area'
import { Separator } from '@adea-ai/ui/components/ui/separator'
import { PropertyList, PropertyTerm, PropertyValue } from '@adea-ai/ui/components/composites/stat'

import { Checkbox } from '@adea-ai/ui/components/ui/checkbox'
import { Input } from '@adea-ai/ui/components/ui/input'
import { EmptyState } from '@adea-ai/ui/components/ui/empty'
import { Spinner } from '@adea-ai/ui/components/ui/spinner'
import { Textarea } from '@adea-ai/ui/components/ui/textarea'
import { ToggleGroup, ToggleGroupItem } from '@adea-ai/ui/components/ui/toggle-group'
import { InputGroup, InputGroupAddon, InputGroupInput } from '@adea-ai/ui/components/ui/input-group'
import { useSettingsConfirm } from './settings/SettingsConfirm'
import { Heading, Text } from '@adea-ai/ui/components/ui/typography'

type QueueView =
  | 'all'
  | 'pending'
  | 'approved'
  | 'auto-retained'
  | 'rejected'
  | 'expired'
  | 'failed'
  | 'dead-letter'

export type MemoryReviewClient = {
  listCandidates: (project?: string, query?: string, status?: string) => Promise<MemoryCandidate[]>
  classifyCandidate: (id: string) => Promise<MemoryCandidateClassification>
  listDerived: (project?: string) => Promise<DerivedMemoryResponse>
  listCanonical: (project?: string) => Promise<CanonicalMemoryPage>
  forget?: (id: string) => Promise<void>
  act: (
    id: string,
    action: MemoryCandidateAction,
    policy: MemoryReviewPolicy,
    edit?: { title: string; content: string }
  ) => Promise<MemoryCandidateActionResult>
  setConsolidationPaused: (paused: boolean) => Promise<void>
  getConsolidationState: () => Promise<{ paused: boolean; canControl: boolean }>
}

function MemoryPolicy(props: {
  policy: MemoryReviewPolicy
  onChange: (policy: MemoryReviewPolicy) => void
}) {
  const patch = (next: Partial<MemoryReviewPolicy>) => props.onChange({ ...props.policy, ...next })
  return (
    <>
      <FieldGroup columns={3}>
        <NumberField
          label="Working ceiling (days)"
          min={1}
          max={7}
          value={props.policy.maxWorkingDays}
          onChange={(maxWorkingDays) => patch({ maxWorkingDays })}
        />
        <NumberField
          label="Durable ceiling (days)"
          min={1}
          max={3650}
          value={props.policy.maxDurableDays}
          onChange={(maxDurableDays) => patch({ maxDurableDays })}
        />
        <NumberField
          label="Candidate expiry (days)"
          min={1}
          max={7}
          value={props.policy.candidateExpiryDays}
          onChange={(candidateExpiryDays) => patch({ candidateExpiryDays })}
        />
      </FieldGroup>
      <Text variant="caption" tone="muted" as="p">
        Candidate processing is manual. Automatic retention and recurring processing remain
        disabled.
      </Text>
    </>
  )
}

// Stored timestamps are ISO strings; show them like the rest of the app and
// keep the raw value when it does not parse.
const formatDate = (value: string) => {
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? value : date.toLocaleDateString()
}
const formatDateTime = (value: string) => {
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString()
}

function CandidateQueue(props: {
  filtered: MemoryCandidate[]
  /** Changes when the results of a different view replace the queue. */
  viewKey: number
  selectedId: string
  selectedIds: Set<string>
  loading: boolean
  error: string
  busy: boolean
  onSelect: (id: string) => void
  onCheck: (ids: Set<string>) => void
  onBulk: (action: MemoryCandidateAction, ids: string[]) => void
}) {
  let viewportRef: HTMLDivElement | undefined
  const [scrollTop, setScrollTop] = createSignal(0)
  const [viewportHeight, setViewportHeight] = createSignal(360)
  const [rowHeight, setRowHeight] = createSignal(ROW_HEIGHT)
  const rows = createMeasuredRows<HTMLDivElement>(setRowHeight)
  const range = () =>
    virtualRange(props.filtered.length, scrollTop(), viewportHeight(), rowHeight())
  // A new view (search, filter or scope) starts at the top once its results
  // replace the previous queue; a refresh of the same view keeps the scroll.
  createEffect(
    () => props.viewKey,
    () => {
      setScrollTop(0)
      if (viewportRef) viewportRef.scrollTop = 0
    },
    { defer: true }
  )
  onSettled(() => {
    const viewportObserver = new ResizeObserver(([entry]) => {
      if (entry.contentRect.height > 0) setViewportHeight(entry.contentRect.height)
    })
    if (viewportRef) viewportObserver.observe(viewportRef)
    return () => viewportObserver.disconnect()
  })
  const updateSelection = (candidate: MemoryCandidate, checked: boolean) => {
    const next = new Set(props.selectedIds)
    if (checked && next.size < MAX_BULK_ACTIONS) next.add(candidate.id)
    else next.delete(candidate.id)
    props.onCheck(next)
  }

  return (
    <div class="flex min-w-0 flex-col gap-2">
      <Card size="flush" class="overflow-hidden">
        <ScrollArea
          ref={(element) => (viewportRef = element)}
          class="h-90"
          tabindex={-1}
          role="list"
          aria-label="Memory candidate queue"
          aria-busy={props.loading ? 'true' : undefined}
          onScroll={(event) => setScrollTop(event.currentTarget.scrollTop)}
        >
          <VirtualWindow totalSize={range().totalHeight} offset={range().offsetTop}>
            <For each={props.filtered.slice(range().start, range().end)}>
              {(candidate) => {
                let rowRef: HTMLDivElement | undefined
                onCleanup(() => {
                  if (!rowRef) return
                  rows.unregister(rowRef)
                })
                return (
                  <div
                    ref={(element) => {
                      rowRef = element
                      rows.register(element)
                    }}
                    role="listitem"
                    class="flex h-18 items-center gap-2 px-2.5"
                  >
                    <Checkbox
                      aria-label={`Select ${candidate.title}`}
                      checked={props.selectedIds.has(candidate.id)}
                      onChange={(checked: boolean) => updateSelection(candidate, checked)}
                    />
                    <ListRow
                      as="button"
                      type="button"
                      tooltip={`${candidate.title}, ${queueStatus(candidate)}`}
                      selected={props.selectedId === candidate.id}
                      aria-label={`${candidate.title}, ${queueStatus(candidate)}`}
                      onClick={() => props.onSelect(candidate.id)}
                      description={candidate.content}
                      truncateDescription
                      class="min-w-0 flex-1 text-left"
                    >
                      {candidate.title}
                    </ListRow>
                    <StatusChip
                      tone={QUEUE_TONES[queueStatus(candidate)]}
                      label={queueStatus(candidate)}
                      role="status"
                    />
                  </div>
                )
              }}
            </For>
          </VirtualWindow>
          <Show when={!props.loading && !props.error && props.filtered.length === 0}>
            <EmptyState
              headingLevel={3}
              title="No candidates match this view"
              detail="Change the search or status filter."
            />
          </Show>
        </ScrollArea>
      </Card>
      <Show when={props.selectedIds.size > 0}>
        <div
          role="group"
          class="flex flex-wrap items-center justify-end gap-2"
          aria-label="Bulk-safe candidate actions"
        >
          <Text variant="micro" tone="muted">
            {props.selectedIds.size}/{MAX_BULK_ACTIONS} selected
          </Text>
          <MemoryButton
            tooltip="Approve selected candidates through the memory policy"
            type="button"
            variant="secondary"
            size="sm"
            disabled={props.busy}
            onClick={() => props.onBulk('approve', [...props.selectedIds])}
          >
            Approve selected
          </MemoryButton>
          <MemoryButton
            tooltip="Reject selected"
            type="button"
            variant="secondary"
            size="sm"
            disabled={props.busy}
            onClick={() => props.onBulk('reject', [...props.selectedIds])}
          >
            Reject selected
          </MemoryButton>
          <MemoryButton
            tooltip="Redact selected"
            type="button"
            variant="secondary"
            size="sm"
            disabled={props.busy}
            onClick={() => props.onBulk('redact', [...props.selectedIds])}
          >
            Redact selected
          </MemoryButton>
        </div>
      </Show>
    </div>
  )
}

const defaultClient: MemoryReviewClient = {
  listCandidates: listMemoryCandidates,
  classifyCandidate: classifyMemoryCandidate,
  listDerived: listDerivedMemories,
  listCanonical: listCanonicalMemories,
  forget: forgetCanonicalMemory,
  act: actOnMemoryCandidate,
  setConsolidationPaused: setMemoryConsolidationPaused,
  getConsolidationState: getMemoryConsolidationState,
}

const QUEUE_VIEWS: QueueView[] = [
  'all',
  'pending',
  'approved',
  'auto-retained',
  'rejected',
  'expired',
  'failed',
  'dead-letter',
]
const queueViewLabel = (view: QueueView) =>
  `${view.charAt(0).toUpperCase()}${view.slice(1).replace('-', ' ')}`
const ROW_HEIGHT = 72
const MAX_BULK_ACTIONS = 25

const DEFAULT_POLICY: MemoryReviewPolicy = {
  autoCommit: false,
  maxWorkingDays: 7,
  maxDurableDays: 365,
  maxActive: 10_000,
  candidateExpiryDays: 7,
  schedule: 'manual',
}

/** Consolidation outcomes that end an approval without a canonical memory. */
const UNSTORED_OUTCOMES = new Set(['dead-letter', 'retry', 'rejected'])

const keepIds = (ids: Set<string>, rows: readonly { id: string }[]) =>
  ids.size === 0 ? ids : new Set(rows.flatMap(({ id }) => (ids.has(id) ? [id] : [])))

/** Quiet period before a scope, query or view change re-fetches the queue. */
const REFRESH_DEBOUNCE_MS = 200

export function MemoryReview(props: {
  project?: string
  maxActive?: number
  client?: MemoryReviewClient
  /** Refresh debounce; defaults to REFRESH_DEBOUNCE_MS. Tests shorten it. */
  refreshDelayMs?: number
}) {
  const confirm = useSettingsConfirm()
  const client = () => props.client ?? defaultClient
  const [candidates, setCandidates] = createSignal<MemoryCandidate[]>([])
  const [viewKey, setViewKey] = createSignal(0)
  const [canonical, setCanonical] = createSignal<AgentMemory[]>([])
  const [canonicalTruncated, setCanonicalTruncated] = createSignal(false)
  const [checkedMemories, setCheckedMemories] = createSignal(new Set<string>())
  const [derived, setDerived] = createSignal<DerivedMemoryResponse | null>(null)
  const [selectedId, setSelectedId] = createSignal('')
  const [selectedIds, setSelectedIds] = createSignal<Set<string>>(new Set())
  const [view, setView] = createSignal<QueueView>('all')
  const [query, setQuery] = createSignal('')
  const [loading, setLoading] = createSignal(true)
  const [busy, setBusy] = createSignal(false)
  const [paused, setPaused] = createSignal(false)
  const [canControl, setCanControl] = createSignal(false)
  const [error, setError] = createSignal('')
  const [notice, setNotice] = createSignal('')
  // The edited policy keeps its other fields when the host changes maxActive.
  const [policy, setPolicy] = createSignal<typeof DEFAULT_POLICY>((current) => ({
    ...(current ?? DEFAULT_POLICY),
    maxActive: props.maxActive ?? DEFAULT_POLICY.maxActive,
  }))
  let refreshVersion = 0
  // A pause or resume the user made while a refresh was reading the old state.
  let pauseVersion = 0
  // The next candidates to arrive belong to a different search or status view.
  let viewChanged = false
  let disposed = false
  onCleanup(() => {
    disposed = true
  })

  // The canonical, derived and consolidation reads depend only on the client
  // and project, so a query or view change refetches the candidates alone.
  let loadedScope: { client: MemoryReviewClient; project: string | undefined } | null = null
  const refresh = async (candidatesOnly = false) => {
    const version = ++refreshVersion
    const scope = { client: client(), project: props.project }
    const full =
      !candidatesOnly ||
      loadedScope?.client !== scope.client ||
      loadedScope?.project !== scope.project
    // Until these reads land the layers are out of date, so a view change that
    // supersedes this refresh has to read them again.
    if (full) loadedScope = null
    const readPauseVersion = pauseVersion
    setLoading(true)
    setError('')
    try {
      const [nextCandidates, scoped] = await Promise.all([
        scope.client.listCandidates(
          scope.project,
          query().trim() || undefined,
          view() === 'all' ? undefined : view()
        ),
        full
          ? Promise.all([
              scope.client.listCanonical(scope.project),
              scope.client.listDerived(scope.project),
              scope.client.getConsolidationState(),
            ])
          : null,
      ])
      if (version !== refreshVersion) return
      setCandidates(nextCandidates)
      if (viewChanged) setViewKey((current) => current + 1)
      viewChanged = false
      setSelectedIds((current) => keepIds(current, nextCandidates))
      if (scoped) {
        const [nextCanonical, nextDerived, consolidationState] = scoped
        const memories = nextCanonical.memories.slice(0, 100)
        setCanonical(memories)
        setCheckedMemories((current) => keepIds(current, memories))
        setCanonicalTruncated(nextCanonical.truncated)
        setDerived(nextDerived)
        if (readPauseVersion === pauseVersion) setPaused(consolidationState.paused)
        setCanControl(consolidationState.canControl)
        loadedScope = scope
      }
      setSelectedId((current) =>
        nextCandidates.some((candidate) => candidate.id === current)
          ? current
          : (nextCandidates[0]?.id ?? '')
      )
    } catch (caught) {
      if (version !== refreshVersion) return
      setError(errorMessage(caught, 'Memory review failed'))
    } finally {
      if (version === refreshVersion) setLoading(false)
    }
  }

  // Re-fetch (debounced) whenever the client, project, query, or view changes.
  createEffect(
    () => ({
      client: client(),
      project: props.project,
      query: query(),
      view: view(),
      delay: props.refreshDelayMs ?? REFRESH_DEBOUNCE_MS,
    }),
    ({ delay }) => {
      ++refreshVersion
      viewChanged = true
      // The visible queue stays until the new results replace it, so typing a
      // search does not blank the list on every keystroke. Actions wait for the
      // refresh (they are disabled while loading), and the bulk selection is
      // cleared because it may name candidates the new view excludes.
      setLoading(true)
      setError('')
      setNotice('')
      setSelectedIds(new Set<string>())
      setEditing(false)
      const timer = window.setTimeout(() => void refresh(true), delay)
      return () => {
        ++refreshVersion
        window.clearTimeout(timer)
      }
    }
  )

  createEffect(
    () => [client(), props.project] as const,
    () => {
      // A different client or project is a different memory: drop every layer,
      // the candidate queue included, instead of showing the previous one.
      loadedScope = null
      setCandidates([])
      setSelectedId('')
      setCanonical([])
      setCheckedMemories(new Set<string>())
      setCanonicalTruncated(false)
      setDerived(null)
      setPaused(false)
      setCanControl(false)
    },
    { defer: true }
  )

  const selected = () => candidates().find((candidate) => candidate.id === selectedId())
  // Every refresh returns new candidate objects. Keying the selection on its id
  // and status keeps a refresh of the same candidate from resetting the edit
  // draft or classifying it again.
  const selectionKey = createMemo(() => {
    const current = selected()
    return current ? `${current.id}\u0000${current.status}` : ''
  })

  // The edit draft and the classification belong to one selection. They reset
  // when the key changes and take the candidate as it is at that moment: a
  // refresh of the same candidate must not overwrite a draft being edited.
  const [editTitle, setEditTitle] = createSignal(() => {
    selectionKey()
    return untrack(selected)?.title ?? ''
  })
  const [editContent, setEditContent] = createSignal(() => {
    selectionKey()
    return untrack(selected)?.content ?? ''
  })
  const [classification, setClassification] = createSignal<MemoryCandidateClassification | null>(
    () => {
      selectionKey()
      return null
    }
  )

  // The edit form is part of that selection too, so it closes with its draft.
  const [editing, setEditing] = createSignal(() => {
    selectionKey()
    return false
  })

  createEffect(selectionKey, () => {
    // The candidate and client as they are when the selection changes; a
    // refresh of the same candidate is not a reason to classify it again.
    const current = untrack(selected)
    if (current?.status !== 'pending') return
    let active = true
    untrack(client)
      .classifyCandidate(current.id)
      .then((result) => {
        if (active) setClassification(result)
        return null
      })
      .catch(() => {
        if (active) setClassification(null)
      })
    return () => {
      active = false
    }
  })

  // Whether the memory an action started on is still the one on screen. A search
  // or status view may change while a bulk action runs: the confirmed items are
  // still acted on, and the refresh at the end reads the view of that moment.
  const currentScope = () => {
    const scope = { client: client(), project: props.project }
    return () => !disposed && scope.client === client() && scope.project === props.project
  }

  async function runAction(
    action: MemoryCandidateAction,
    ids = selected() ? [selected()!.id] : [],
    edit?: { title: string; content: string }
  ) {
    if (busy() || loading()) return
    const actionVersion = refreshVersion
    const boundedIds = ids.slice(0, MAX_BULK_ACTIONS)
    if (!boundedIds.length) return
    const canonicalWrite = ['approve', 'edit-approve', 'working', 'supersede', 'retry'].includes(
      action
    )
    // The runtime refuses these while consolidation is paused, some of them half way.
    if (canonicalWrite && paused()) {
      setNotice('')
      setError('Consolidation is paused, so nothing was changed. Resume it and try again.')
      return
    }
    const destructive = action === 'reject' || action === 'redact'
    const subject = `${boundedIds.length} candidate${boundedIds.length === 1 ? '' : 's'}`
    if (
      (canonicalWrite || destructive) &&
      !(await confirm(
        canonicalWrite
          ? `Confirm ${action.replace('-', ' ')} for ${subject}? Canonical memory may change only if backend policy approves.`
          : `Confirm ${action} for ${subject}?`,
        { destructive }
      ))
    ) {
      return
    }
    if (disposed || actionVersion !== refreshVersion || loading() || busy()) return
    const actionClient = client()
    const actionPolicy = policy()
    const current = currentScope()
    setBusy(true)
    setError('')
    setNotice('')
    try {
      const results: MemoryCandidateActionResult[] = []
      const failed = new Set<string>()
      for (const id of boundedIds) {
        try {
          results.push(await actionClient.act(id, action, actionPolicy, edit))
        } catch (caught) {
          if (boundedIds.length === 1) throw caught
          failed.add(id)
        }
        if (!current()) return
      }
      const unstored = canonicalWrite
        ? results.filter((result) => !result.memory_id && UNSTORED_OUTCOMES.has(result.status))
            .length
        : 0
      const reviews = results.filter(
        (result) => result.status === 'review' || result.decision?.decision === 'review'
      ).length
      const writes = results.filter((result) => Boolean(result.memory_id)).length
      if (failed.size) {
        setNotice(
          `${results.length} of ${boundedIds.length} candidate actions recorded. ${failed.size} failed.`
        )
      } else if (unstored) {
        setNotice(
          `${unstored} of ${boundedIds.length} candidate(s) not stored; canonical memory did not change for those records.`
        )
      } else if (reviews) {
        setNotice(
          `${reviews} candidate(s) remain in review; no canonical memory changed for those records.`
        )
      } else if (writes) {
        setNotice(`Canonical memory updated for ${writes} candidate(s).`)
      } else {
        setNotice(`${action.replace('-', ' ')} recorded for ${boundedIds.length} candidate(s).`)
      }
      setEditing(false)
      setSelectedIds(failed)
      await refresh()
    } catch (caught) {
      if (current()) setError(errorMessage(caught, `Memory candidate ${action} failed`))
    } finally {
      if (!disposed) setBusy(false)
    }
  }

  async function forgetSelected() {
    const forget = client().forget
    const ids = [...checkedMemories()].slice(0, MAX_BULK_ACTIONS)
    if (!forget || !ids.length || busy() || loading()) return
    const version = refreshVersion
    if (
      !(await confirm(
        `Forget ${ids.length} selected memories? Their content will be redacted, and the audit trail will retain the action.`,
        { destructive: true }
      ))
    )
      return
    if (disposed || version !== refreshVersion || busy() || loading()) return
    const current = currentScope()
    setBusy(true)
    setError('')
    setNotice('')
    const failed = new Set<string>()
    try {
      for (const id of ids) {
        try {
          await forget(id)
        } catch {
          failed.add(id)
        }
        if (!current()) return
      }
      setCheckedMemories(failed)
      const forgotten = new Set(ids.filter((id) => !failed.has(id)))
      setCanonical((items) => items.filter((memory) => !forgotten.has(memory.id)))
      await refresh()
      if (current())
        setNotice(
          `${ids.length - failed.size} of ${ids.length} memories forgotten.${failed.size ? ` ${failed.size} failed.` : ''}`
        )
    } finally {
      if (!disposed) setBusy(false)
    }
  }

  async function togglePause() {
    setBusy(true)
    setError('')
    try {
      const next = !paused()
      await client().setConsolidationPaused(next)
      pauseVersion++
      setPaused(next)
      setNotice(`Consolidation ${next ? 'paused' : 'resumed'}.`)
    } catch (caught) {
      setError(errorMessage(caught, 'Consolidation control failed'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <section
      class="flex min-w-0 flex-col gap-4"
      aria-labelledby="memory-review-title"
      data-m7-memory-review=""
    >
      <Separator class="my-2" />
      <header class="flex flex-wrap items-start justify-between gap-2">
        <div class="flex min-w-0 flex-col gap-1">
          <Text variant="overline">Review before retention</Text>
          <Heading size="card" id="memory-review-title">
            Memory control center
          </Heading>
          <Text variant="caption" tone="muted" as="p">
            Inspect candidates, canonical recall, and derived reasoning as separate layers.
          </Text>
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <MemoryButton
            type="button"
            variant="secondary"
            size="sm"
            disabled={busy() || !canControl()}
            tooltip={
              !canControl()
                ? 'Owner authorization is required.'
                : busy()
                  ? 'Wait for the current memory operation to finish.'
                  : paused()
                    ? 'Resume consolidation of reviewed memory candidates.'
                    : 'Pause consolidation while reviewing memory candidates.'
            }
            onClick={() => void togglePause()}
          >
            {paused() ? (
              <Play size={14} aria-hidden="true" />
            ) : (
              <Pause size={14} aria-hidden="true" />
            )}
            {paused() ? 'Resume consolidation' : 'Pause consolidation'}
          </MemoryButton>
          <MemoryButton
            tooltip={
              loading() || busy()
                ? 'Wait for the current memory operation to finish.'
                : 'Reload memory candidates and retention state.'
            }
            type="button"
            variant="secondary"
            size="sm"
            disabled={loading() || busy()}
            onClick={() => void refresh()}
          >
            {loading() ? (
              <Spinner size="inline" label={false} />
            ) : (
              <RefreshCw size={14} aria-hidden="true" />
            )}{' '}
            Refresh
          </MemoryButton>
        </div>
      </header>

      <FieldSet aria-label="Memory retention policy">
        <MemoryPolicy policy={policy()} onChange={setPolicy} />
      </FieldSet>
      <div class="flex flex-wrap items-start gap-2">
        <InputGroup class="min-w-56 flex-1">
          <InputGroupAddon>
            <Search aria-hidden="true" />
          </InputGroupAddon>
          <InputGroupInput
            type="search"
            aria-label="Search memory candidates"
            value={query()}
            onInput={(event) => setQuery(event.target.value)}
            placeholder="Search candidate content, project, or source"
          />
        </InputGroup>
        <ToggleGroup
          class="max-w-full flex-wrap"
          aria-label="Candidate status views"
          value={view()}
          onChange={(value: string | null) => value && setView(value as QueueView)}
        >
          <For each={QUEUE_VIEWS}>
            {(status) => (
              <Tooltip>
                <TooltipTrigger as={ToggleGroupItem} value={status} size="xs" variant="outline">
                  {queueViewLabel(status)}
                </TooltipTrigger>
                <TooltipContent>
                  {status === 'all'
                    ? 'Show every memory candidate status'
                    : `Show ${status.replace('-', ' ')} memory candidates`}
                </TooltipContent>
              </Tooltip>
            )}
          </For>
        </ToggleGroup>
      </div>

      <Show
        when={!error()}
        fallback={
          <Text as="p" role="status">
            {error()}
          </Text>
        }
      >
        <Show when={notice()}>
          <Text as="p" role="status">
            {notice()}
          </Text>
        </Show>
      </Show>

      <div class="memory-review-layout">
        <CandidateQueue
          filtered={candidates()}
          viewKey={viewKey()}
          selectedId={selectedId()}
          selectedIds={selectedIds()}
          loading={loading()}
          error={error()}
          busy={busy() || loading()}
          onSelect={setSelectedId}
          onCheck={setSelectedIds}
          onBulk={(action, ids) => void runAction(action, ids)}
        />
        <CandidateDetail
          selected={selected()}
          classification={classification()}
          busy={busy() || loading()}
          editing={editing()}
          editTitle={editTitle()}
          editContent={editContent()}
          onEditing={setEditing}
          onTitle={setEditTitle}
          onContent={setEditContent}
          onAction={(action, edit) => void runAction(action, undefined, edit)}
        />
      </div>

      <MemoryLayers
        canonical={canonical()}
        canonicalTruncated={canonicalTruncated()}
        derived={derived()}
        candidates={candidates()}
        forgetEnabled={Boolean(client().forget)}
        checked={checkedMemories()}
        busy={busy() || loading()}
        onCheck={(id, checked) => {
          const next = new Set(checkedMemories())
          if (!checked) next.delete(id)
          else if (next.size < MAX_BULK_ACTIONS) next.add(id)
          setCheckedMemories(next)
        }}
        onForget={() => void forgetSelected()}
      />
    </section>
  )
}

function CandidateDetail(props: {
  selected?: MemoryCandidate
  classification: MemoryCandidateClassification | null
  busy: boolean
  editing: boolean
  editTitle: string
  editContent: string
  onEditing: (editing: boolean) => void
  onTitle: (title: string) => void
  onContent: (content: string) => void
  onAction: (action: MemoryCandidateAction, edit?: { title: string; content: string }) => void
}) {
  return (
    <Card size="sm" class="min-w-0">
      <CardContent>
        <Show
          when={props.selected}
          fallback={
            <Text variant="caption" tone="muted" as="p">
              Select a candidate.
            </Text>
          }
        >
          {(selected) => (
            <article class="flex min-w-0 flex-col gap-3" aria-live="polite">
              <div class="flex min-w-0 flex-col gap-1">
                <Text variant="overline">Candidate · not canonical</Text>
                <Heading size="subsection">{selected().title}</Heading>
              </div>
              {props.editing ? (
                <div class="flex flex-col gap-3">
                  <FormField label="Proposed title">
                    <Input
                      value={props.editTitle}
                      onInput={(event) => props.onTitle(event.target.value)}
                    />
                  </FormField>
                  <FormField label="Proposed content">
                    <Textarea
                      rows={5}
                      size="comfortable"
                      value={props.editContent}
                      onInput={(event) => props.onContent(event.target.value)}
                    />
                  </FormField>
                </div>
              ) : (
                <Text variant="caption" tone="muted" as="p">
                  {selected().content}
                </Text>
              )}
              <CandidateMetadata selected={selected()} classification={props.classification} />
              <Show
                when={selected().status === 'pending'}
                fallback={
                  <Text variant="caption" tone="muted" as="p">
                    This candidate is terminal. Its stored outcome is shown above; no new
                    classification or action was run.
                  </Text>
                }
              >
                <CandidateActions
                  busy={props.busy}
                  retryable={
                    selected().consolidation?.status === 'dead-letter' ||
                    selected().consolidation?.status === 'retry'
                  }
                  editing={props.editing}
                  editTitle={props.editTitle}
                  editContent={props.editContent}
                  onEditing={props.onEditing}
                  onAction={props.onAction}
                />
              </Show>
            </article>
          )}
        </Show>
      </CardContent>
    </Card>
  )
}

function CandidateMetadata(props: {
  selected: MemoryCandidate
  classification: MemoryCandidateClassification | null
}) {
  return (
    <>
      <PropertyList>
        <PropertyTerm>Content type</PropertyTerm>
        <PropertyValue>{props.selected.content_type}</PropertyValue>
        <PropertyTerm>Retention</PropertyTerm>
        <PropertyValue>{props.selected.retention_tier}</PropertyValue>
        <PropertyTerm>Scope</PropertyTerm>
        <PropertyValue>{props.selected.scope}</PropertyValue>
        <PropertyTerm>Confidence</PropertyTerm>
        <PropertyValue>{Math.round(props.selected.confidence * 100)}%</PropertyValue>
        <PropertyTerm>Sensitivity</PropertyTerm>
        <PropertyValue>{props.selected.sensitivity}</PropertyValue>
        <PropertyTerm>Expires</PropertyTerm>
        <PropertyValue>{formatDate(props.selected.expires_at)}</PropertyValue>
        <PropertyTerm>Classification</PropertyTerm>
        <PropertyValue>
          {props.selected.consolidation?.classification ??
            props.classification?.classification ??
            'Not evaluated'}
        </PropertyValue>
        <PropertyTerm>Policy version</PropertyTerm>
        <PropertyValue>
          {props.selected.consolidation?.policy_version ?? 'Not evaluated'}
        </PropertyValue>
        <Show when={props.selected.consolidation}>
          {(consolidation) => (
            <>
              <PropertyTerm>Decision</PropertyTerm>
              <PropertyValue>{consolidation().decision}</PropertyValue>
              <PropertyTerm>Job status</PropertyTerm>
              <PropertyValue>{consolidation().status}</PropertyValue>
              <PropertyTerm>Attempts</PropertyTerm>
              <PropertyValue>{consolidation().attempts}</PropertyValue>
              <PropertyTerm>Canonical memory</PropertyTerm>
              <PropertyValue>{consolidation().memory_id ?? 'None'}</PropertyValue>
              <PropertyTerm>Last error</PropertyTerm>
              <PropertyValue>{consolidation().last_error ?? 'None'}</PropertyValue>
              <PropertyTerm>Evaluated</PropertyTerm>
              <PropertyValue>{formatDateTime(consolidation().updated_at)}</PropertyValue>
            </>
          )}
        </Show>
      </PropertyList>
      <Show when={props.classification}>
        <Text variant="caption" tone="muted" as="p">
          {props.classification!.explanation}
        </Text>
      </Show>
      <Show when={!props.classification && props.selected.consolidation}>
        <Text variant="caption" tone="muted" as="p">
          {props.selected.consolidation!.explanation ??
            `Stored policy decision ${props.selected.consolidation!.decision} ended as ${props.selected.consolidation!.status}`}
          {props.selected.consolidation!.memory_id
            ? ` and created canonical memory ${props.selected.consolidation!.memory_id}`
            : ' without creating canonical memory'}
          {props.selected.consolidation!.reason_code
            ? ` (reason: ${props.selected.consolidation!.reason_code})`
            : ''}
          .
        </Text>
      </Show>
      <Accordion collapsible>
        <AccordionItem value="details">
          <AccordionTrigger>Provenance and support</AccordionTrigger>
          <AccordionContent>
            <div class="flex flex-col gap-2">
              <CodeBlock
                code={JSON.stringify(props.selected.provenance, null, 2)}
                language="json"
                title="Provenance"
                complete
                wrap
                maxHeight={140}
              />
              <Text variant="caption" tone="muted" as="p">
                Supporting memories:{' '}
                {(
                  props.classification?.supporting_memory_ids ??
                  props.selected.consolidation?.supporting_memory_ids ??
                  []
                ).join(', ') || 'None'}
              </Text>
            </div>
          </AccordionContent>
        </AccordionItem>
      </Accordion>
    </>
  )
}

function CandidateActions(props: {
  busy: boolean
  retryable: boolean
  editing: boolean
  editTitle: string
  editContent: string
  onEditing: (editing: boolean) => void
  onAction: (action: MemoryCandidateAction, edit?: { title: string; content: string }) => void
}) {
  return (
    <div class="flex flex-wrap items-center gap-2">
      <MemoryButton
        tooltip="Approve canonical memory"
        variant="secondary"
        size="sm"
        type="button"
        disabled={props.busy}
        onClick={() => props.onAction('approve')}
      >
        <ShieldCheck size={14} aria-hidden="true" /> Approve canonical memory
      </MemoryButton>
      <Show
        when={props.editing}
        fallback={
          <MemoryButton
            tooltip="Edit and approve"
            type="button"
            variant="secondary"
            size="sm"
            disabled={props.busy}
            onClick={() => props.onEditing(true)}
          >
            Edit and approve
          </MemoryButton>
        }
      >
        <MemoryButton
          tooltip="Confirm edit and approve"
          variant="secondary"
          size="sm"
          type="button"
          disabled={props.busy || !props.editTitle.trim() || !props.editContent.trim()}
          onClick={() =>
            props.onAction('edit-approve', {
              title: props.editTitle,
              content: props.editContent,
            })
          }
        >
          Confirm edit and approve
        </MemoryButton>
      </Show>
      <MemoryButton
        tooltip="Keep working"
        type="button"
        variant="secondary"
        size="sm"
        disabled={props.busy}
        onClick={() => props.onAction('working')}
      >
        Keep working
      </MemoryButton>
      <MemoryButton
        tooltip="Review and supersede"
        type="button"
        variant="secondary"
        size="sm"
        disabled={props.busy}
        onClick={() => props.onAction('supersede')}
      >
        Review and supersede
      </MemoryButton>
      <Show when={props.retryable}>
        <MemoryButton
          tooltip="Retry the last failed request."
          type="button"
          variant="secondary"
          size="sm"
          disabled={props.busy}
          onClick={() => props.onAction('retry')}
        >
          Retry
        </MemoryButton>
      </Show>
      <MemoryButton
        tooltip="Reject"
        type="button"
        variant="secondary"
        size="sm"
        disabled={props.busy}
        onClick={() => props.onAction('reject')}
      >
        Reject
      </MemoryButton>
      <MemoryButton
        tooltip="Redact"
        type="button"
        variant="secondary"
        size="sm"
        disabled={props.busy}
        onClick={() => props.onAction('redact')}
      >
        Redact
      </MemoryButton>
    </div>
  )
}

function MemoryLayers(props: {
  canonical: AgentMemory[]
  canonicalTruncated: boolean
  derived: DerivedMemoryResponse | null
  candidates: MemoryCandidate[]
  forgetEnabled: boolean
  checked: Set<string>
  busy: boolean
  onCheck: (id: string, checked: boolean) => void
  onForget: () => void
}) {
  const timeline = createMemo(() =>
    [
      ...props.canonical.map((memory) => ({
        title: memory.title,
        timestamp: memory.updated_at,
        status: memory.status ?? 'active',
        kind: 'Memory',
      })),
      ...props.candidates.map((candidate) => ({
        title: candidate.title,
        timestamp: candidate.updated_at,
        status: queueStatus(candidate),
        kind: 'Candidate',
      })),
    ]
      .toSorted((left, right) => Date.parse(right.timestamp) - Date.parse(left.timestamp))
      .slice(0, 100)
  )
  return (
    <>
      <Card size="sm" role="region" aria-labelledby="memory-timeline-title">
        <CardHeader>
          <Heading size="subsection" id="memory-timeline-title">
            Memory timeline
          </Heading>
        </CardHeader>
        <CardContent>
          <Show
            when={timeline().length}
            fallback={
              <Text as="p" tone="muted">
                No memory activity in this view.
              </Text>
            }
          >
            <ScrollArea class="max-h-65" tabindex={0} aria-label="Memory timeline entries">
              <ItemGroup listLabel="Recent memories and candidates">
                <For each={timeline()}>
                  {(event) => (
                    <ItemGroupEntry variant="outline" size="sm">
                      <ItemTitle>{event.title}</ItemTitle>
                      <ItemDescription>
                        {event.kind} · {event.status} · {formatDateTime(event.timestamp)}
                      </ItemDescription>
                    </ItemGroupEntry>
                  )}
                </For>
              </ItemGroup>
            </ScrollArea>
          </Show>
        </CardContent>
      </Card>
      <div class="memory-layer-grid">
        <Card size="sm" class="min-w-0" role="region" aria-labelledby="canonical-memory-title">
          <CardHeader>
            <Text variant="overline">Recall</Text>
            <Heading size="subsection" id="canonical-memory-title">
              Canonical memory
            </Heading>
            <Text variant="caption" tone="muted" as="p">
              Durable records eligible for recall and evidence-backed answers.
            </Text>
            <Show when={props.canonicalTruncated}>
              <Text variant="caption" tone="muted" as="p" role="status">
                Partial list: the export reached its size limit. Choose a project to see the rest.
              </Text>
            </Show>
            <Show when={props.checked.size > 0}>
              <MemoryButton
                tooltip="Forget the selected canonical memories after confirmation"
                size="sm"
                variant="secondary"
                disabled={props.busy}
                onClick={props.onForget}
              >
                Forget selected ({props.checked.size})
              </MemoryButton>
            </Show>
          </CardHeader>
          <CardContent>
            <ScrollArea class="max-h-65" tabindex={-1}>
              <ItemGroup listLabel="Canonical memory records">
                <For each={props.canonical}>
                  {(memory) => (
                    <ItemGroupEntry variant="outline" size="sm">
                      <Show when={props.forgetEnabled && memory.status !== 'retracted'}>
                        <Checkbox
                          aria-label={`Select memory ${memory.title}`}
                          checked={props.checked.has(memory.id)}
                          disabled={
                            props.busy ||
                            (props.checked.size >= MAX_BULK_ACTIONS &&
                              !props.checked.has(memory.id))
                          }
                          onChange={(checked: boolean) => props.onCheck(memory.id, checked)}
                        />
                      </Show>
                      <ItemTitle>{memory.title}</ItemTitle>
                      <ItemDescription>{memory.content}</ItemDescription>
                      <ItemDescription>
                        {memory.status ?? 'active'}
                        {memory.supersedes_id ? ` · supersedes ${memory.supersedes_id}` : ''}
                        {memory.source ? ` · from ${memory.source}` : ''}
                      </ItemDescription>
                    </ItemGroupEntry>
                  )}
                </For>
              </ItemGroup>
            </ScrollArea>
          </CardContent>
        </Card>
        <Card size="sm" class="min-w-0" role="region" aria-labelledby="derived-memory-title">
          <CardHeader>
            <Text variant="overline">Reflect</Text>
            <Heading size="subsection" id="derived-memory-title">
              Derived · not canonical
            </Heading>
            <Text variant="caption" tone="muted" as="p">
              Recomputed interpretations are never source evidence or citation authority.
            </Text>
          </CardHeader>
          <CardContent>
            <ScrollArea class="max-h-65" tabindex={-1}>
              <ItemGroup listLabel="Derived memory representations">
                <For each={props.derived?.representations.slice(0, 20) ?? []}>
                  {(item) => (
                    <ItemGroupEntry variant="outline" size="sm">
                      <ItemTitle>
                        {item.kind}: {item.statement}
                      </ItemTitle>
                      <ItemDescription>
                        Supports: {item.supporting_memory_ids.join(', ') || 'None'}
                      </ItemDescription>
                      <ItemDescription>
                        Opposes: {item.contradicting_memory_ids.join(', ') || 'None'}
                      </ItemDescription>
                    </ItemGroupEntry>
                  )}
                </For>
              </ItemGroup>
            </ScrollArea>
          </CardContent>
        </Card>
      </div>
    </>
  )
}

const QUEUE_TONES: Record<Exclude<QueueView, 'all'>, StatusTone> = {
  pending: 'info',
  approved: 'success',
  'auto-retained': 'success',
  rejected: 'danger',
  failed: 'danger',
  'dead-letter': 'danger',
  expired: 'neutral',
}

function queueStatus(candidate: MemoryCandidate): Exclude<QueueView, 'all'> {
  const job = candidate.consolidation
  if (candidate.status === 'expired') return 'expired'
  if (candidate.status === 'accepted' && job?.decision === 'auto-retain') return 'auto-retained'
  if (candidate.status === 'accepted') return 'approved'
  if (['cancelled', 'rejected', 'redacted'].includes(candidate.status)) return 'rejected'
  if (job?.status === 'dead-letter') return 'dead-letter'
  if (job?.status === 'retry') return 'failed'
  return 'pending'
}
