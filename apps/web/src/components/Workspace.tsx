import { Tooltip, TooltipContent, TooltipTrigger } from '@adea-ai/ui/components/ui/tooltip'
import { BookOpen, FileText, History } from '@lucide/solid'
import {
  createEffect,
  createMemo,
  For,
  Loading,
  Match,
  Show,
  Switch,
  lazy,
  untrack,
} from 'solid-js'
import { Dynamic } from '@solidjs/web'
import { AppIcon } from './AppIcon'

import { Badge } from '@adea-ai/ui/components/ui/badge'
import { Text } from '@adea-ai/ui/components/ui/typography'
import { ActionButton } from '@adea-ai/ui/components/composites/action-button'
import { EmptyState } from '@adea-ai/ui/components/ui/empty'
import { Tabs, TabsList, TabsTrigger } from '@adea-ai/ui/components/ui/tabs'
import type {
  AnswerResponse,
  BrainDocument,
  BrainGraphNode,
  BrainGraphPage,
  Evidence,
  ReflectResponse,
} from '../types'
import { evidenceDocumentId } from './evidenceDocument'

const tabs = [
  { id: 'answer', label: 'Answer', icon: AppIcon },
  { id: 'document', label: 'Document', icon: BookOpen },
  { id: 'sources', label: 'Evidence', icon: FileText },
  { id: 'timeline', label: 'Timeline', icon: History },
] as const

export type WorkspaceTab = (typeof tabs)[number]['id'] | 'graph'

// Result-only views stay inert until a search returns an answer or evidence.
// The Document tab is the default primary view and Graph remains an explicit
// separate view, so neither is gated.
const resultGatedTabs = new Set<WorkspaceTab>(['answer', 'sources', 'timeline'])
const loadKnowledgeGraphView = () => import('./KnowledgeGraphView')
const LazyKnowledgeGraphView = lazy(loadKnowledgeGraphView)
// An open document and an inspected passage only render once the reader picks one, so the
// document views (with the accordion, breadcrumb and metadata list they use) load on demand.
const loadDocumentViews = () => import('./DocumentViews')
const BrainDocumentView = lazy(() =>
  loadDocumentViews().then((module) => ({ default: module.BrainDocumentView }))
)
const DocumentView = lazy(() =>
  loadDocumentViews().then((module) => ({ default: module.DocumentView }))
)

// Answer, reflection and timeline only render once a search returns, so they load on demand
// and stay out of the startup chunk (with the card and callout they use).
const loadWorkspaceResults = () => import('./WorkspaceResults')
const AnswerView = lazy(() =>
  loadWorkspaceResults().then((module) => ({ default: module.AnswerView }))
)
const ReflectionView = lazy(() =>
  loadWorkspaceResults().then((module) => ({ default: module.ReflectionView }))
)
const TimelineView = lazy(() =>
  loadWorkspaceResults().then((module) => ({ default: module.TimelineView }))
)
/** Fetch them ahead of use, so a runtime that is restarting can fail a request but not the page. */
export const preloadWorkspaceViews = () =>
  Promise.all([loadDocumentViews(), loadWorkspaceResults(), loadKnowledgeGraphView()])

// The first opened document can arrive before the document views' chunk does.
function DocumentLoading() {
  return (
    <EmptyState
      class="self-stretch"
      title="Opening document"
      detail="Loading the canonical indexed content…"
      announceAs="status"
      busy
    />
  )
}

// The first inspected passage can arrive before the document views' chunk does.
function EvidenceLoading() {
  return (
    <EmptyState
      class="self-stretch"
      title="Opening evidence"
      detail="Loading the retrieved passage…"
      announceAs="status"
      busy
    />
  )
}

// A search can finish before the result views' chunk does; keep the pane busy until it arrives.
function ResultsLoading() {
  return (
    <EmptyState
      class="self-stretch"
      title="Loading results"
      detail="Preparing the answer view…"
      announceAs="status"
      busy
    />
  )
}

// A failed request reported above a surface that is still worth showing.
function RequestRecovery(props: { message: string; onRetry: () => void }) {
  return (
    <div class="m-3 flex flex-wrap items-center gap-2" role="group" aria-label="Request recovery">
      <Text as="p" role="status">
        {props.message}
      </Text>
      <ActionButton
        tooltip="Retry the failed request"
        variant="outline"
        size="sm"
        type="button"
        onClick={props.onRetry}
      >
        Try again
      </ActionButton>
    </div>
  )
}

export function Workspace(props: {
  query: string
  answer: AnswerResponse | null
  /** The host handles search-result navigation when false. */
  selectResultOnChange?: boolean
  reflection: ReflectResponse | null
  evidence: Evidence[]
  selected: number
  loading: boolean
  error: string
  document: BrainDocument | null
  documentLoading: boolean
  /** Why the last chosen document could not be opened. */
  documentError?: string
  onRetryDocument?: () => void
  /** The host handles document-selection navigation when false. */
  selectDocumentOnChange?: boolean
  graph: BrainGraphPage | null
  graphLoading: boolean
  graphAppendLoading?: boolean
  graphPaginationReady?: boolean
  graphError: string
  onLoadMoreGraph?: () => void
  onRetryGraph?: () => void
  tab: WorkspaceTab
  onTabChange: (tab: WorkspaceTab) => void
  onSelect: (index: number) => void
  onSelectDocument: (id: string) => void
  onFocusGraphNode?: (node: BrainGraphNode) => void
  graphFocused?: boolean
  onResetGraphFocus?: () => void
  graphEdgeKind?: BrainGraphPage['edges'][number]['kind'] | 'all'
  onGraphEdgeKindChange?: (kind: BrainGraphPage['edges'][number]['kind'] | 'all') => void
  graphOrigin?: NonNullable<BrainGraphPage['edges'][number]['origin']> | 'all'
  onGraphOriginChange?: (
    origin: NonNullable<BrainGraphPage['edges'][number]['origin']> | 'all'
  ) => void
  graphCanGoBack?: boolean
  graphCanGoForward?: boolean
  onGraphBack?: () => void
  onGraphForward?: () => void
  graphMinConfidence?: number | null
  onGraphMinConfidenceChange?: (confidence: number | null) => void
  onRetry: () => void
}) {
  // Loading also covers the first status read on the document tab. Searches and
  // reflections select the answer tab immediately, ahead of the idle preload.
  const resultsExpected = createMemo(() =>
    Boolean((props.loading && props.tab === 'answer') || props.answer || props.reflection)
  )
  createEffect(resultsExpected, (expected) => {
    if (expected) void loadWorkspaceResults()
  })
  const error = () => props.error
  const active = () => props.evidence[props.selected] ?? null
  const hasResults = () =>
    props.answer !== null || props.reflection !== null || props.evidence.length > 0
  const selectEvidenceByChunkId = (chunkId: string) => {
    const next = props.evidence.findIndex((item) => item.chunk_id === chunkId)
    if (next >= 0) {
      props.onSelect(next)
      props.onTabChange('sources')
    }
  }

  // Latches on the first graph visit.
  const graphVisited = createMemo<boolean>((visited) => visited === true || props.tab === 'graph')

  // A refreshed object for the same document updates its contents without stealing the active tab.
  const activeDocumentId = createMemo(() => props.document?.id)
  // The opt-out flags are read when the document or result arrives; changing
  // a flag alone must not navigate, so they stay out of the computes.
  createEffect(
    activeDocumentId,
    (documentId) => {
      if (documentId && untrack(() => props.selectDocumentOnChange) !== false)
        props.onTabChange('document')
    },
    { defer: true }
  )
  const latestResult = createMemo(() => props.answer || props.reflection)
  createEffect(
    latestResult,
    (result) => {
      if (result && untrack(() => props.selectResultOnChange) !== false) props.onTabChange('answer')
    },
    { defer: true }
  )
  // Keep an explicitly submitted search visible while retrieval is in
  // flight. The result tab is hidden from the tab strip until evidence
  // arrives, but redirecting it immediately would replace the loading
  // state with the idle document view.
  const resultTabEmpty = createMemo(
    () => !props.loading && !hasResults() && resultGatedTabs.has(props.tab)
  )
  createEffect(resultTabEmpty, (empty) => {
    if (empty) props.onTabChange('document')
  })

  // The shared Tabs revert a controlled value that is absent from the
  // collection, so every tab must stay listed while a search is in flight.
  const availableTabs = () =>
    tabs.filter(({ id }) => id === 'document' || hasResults() || props.loading)

  // Graph is not a strip tab. The strip stays mounted behind the graph,
  // showing the last tab, so returning from the graph does not rebuild it.
  const stripTab = createMemo<WorkspaceTab>((previous) =>
    props.tab === 'graph' ? (previous ?? 'document') : props.tab
  )

  return (
    <div class="workspace m7-knowledge-workspace" data-m7-knowledge-workspace="">
      <Tabs
        class="h-topbar shrink-0 justify-end"
        hidden={props.tab === 'graph'}
        value={stripTab()}
        onChange={(value) => {
          // The hidden strip may revert to a listed tab while the graph is
          // open; that must not navigate away from the graph.
          if (props.tab !== 'graph') props.onTabChange(value as WorkspaceTab)
        }}
      >
        <TabsList appearance="underline" fill aria-label="Result views">
          <For each={availableTabs()}>
            {({ id, label, icon }) => (
              <Tooltip>
                <TooltipTrigger as={TabsTrigger} value={id}>
                  <Dynamic component={icon} size={16} />
                  {label}
                  <Show when={id === 'document' && props.document}>
                    <Badge variant="secondary">1</Badge>
                  </Show>
                  <Show when={id === 'sources' && props.evidence.length > 0}>
                    <Badge variant="secondary">{props.evidence.length}</Badge>
                  </Show>
                </TooltipTrigger>
                <TooltipContent>{`Show ${label.toLowerCase()} for this search`}</TooltipContent>
              </Tooltip>
            )}
          </For>
        </TabsList>
      </Tabs>
      <Show
        when={
          error() &&
          (props.tab === 'graph' ||
            (props.tab === 'document' &&
              (props.document || props.documentLoading || props.documentError)))
        }
      >
        <RequestRecovery message={error()} onRetry={props.onRetry} />
      </Show>
      <Show when={props.tab === 'document' && props.document && props.documentError}>
        {(message) => (
          <RequestRecovery message={message()} onRetry={() => props.onRetryDocument?.()} />
        )}
      </Show>
      {/* The graph view is built once, on its first visit, and then only hidden,
          so returning to the graph does not rebuild every node, control and
          tooltip. It loads no data while hidden: graph fetches are gated on
          the graph tab being active. */}
      <Show when={graphVisited()}>
        <div class={props.tab === 'graph' ? 'contents' : undefined} hidden={props.tab !== 'graph'}>
          <Loading
            fallback={
              <EmptyState
                class="self-stretch"
                title="Loading knowledge graph"
                detail="Loading graph view…"
                announceAs="status"
                busy
              />
            }
          >
            <LazyKnowledgeGraphView
              graph={props.graph}
              graphLoading={props.graphLoading}
              graphAppendLoading={props.graphAppendLoading ?? false}
              graphPaginationReady={props.graphPaginationReady ?? true}
              graphError={props.graphError}
              onLoadMore={props.onLoadMoreGraph}
              onRetry={props.onRetryGraph}
              evidence={props.evidence}
              onSelect={selectEvidenceByChunkId}
              onSelectDocument={props.onSelectDocument}
              onFocusGraphNode={props.onFocusGraphNode}
              graphFocused={props.graphFocused ?? false}
              onResetGraphFocus={props.onResetGraphFocus}
              graphEdgeKind={props.graphEdgeKind ?? 'all'}
              onGraphEdgeKindChange={props.onGraphEdgeKindChange}
              graphOrigin={props.graphOrigin ?? 'all'}
              onGraphOriginChange={props.onGraphOriginChange}
              graphCanGoBack={props.graphCanGoBack ?? false}
              graphCanGoForward={props.graphCanGoForward ?? false}
              onGraphBack={props.onGraphBack}
              onGraphForward={props.onGraphForward}
              graphMinConfidence={props.graphMinConfidence ?? null}
              onGraphMinConfidenceChange={props.onGraphMinConfidenceChange}
            />
          </Loading>
        </div>
      </Show>
      <Switch>
        {/* An open document stays mounted while the next one loads and then
            updates in place, instead of being torn down for a placeholder and
            rebuilt. The placeholder only shows when nothing is open yet. */}
        <Match when={props.tab === 'document' && props.document}>
          <Loading fallback={<DocumentLoading />}>
            <BrainDocumentView
              document={props.document!}
              citedChunk={
                active() && evidenceDocumentId(active()!) === props.document!.id
                  ? active()!.chunk_id
                  : undefined
              }
              busy={props.documentLoading}
              onSelectDocument={props.onSelectDocument}
            />
          </Loading>
        </Match>
        <Match when={props.documentLoading && props.tab === 'document'}>
          <EmptyState
            class="self-stretch"
            title="Opening document"
            detail="Loading the canonical indexed content…"
            announceAs="status"
            busy
          />
        </Match>
        <Match when={props.tab === 'document' && props.documentError}>
          {(message) => (
            <EmptyState
              class="self-stretch"
              title="Document unavailable"
              detail={message()}
              action={() => props.onRetryDocument?.()}
              announceAs="alert"
            />
          )}
        </Match>
        {/* Rendered by the kept-alive graph pane above. */}
        <Match when={props.tab === 'graph'}>{null}</Match>
        <Match when={error()}>
          {(message) => (
            <EmptyState
              class="self-stretch"
              title="Cortana could not reach the brain"
              detail={`${message().replace(/[.!?\s]+$/, '')}. Start the API, or add ?demo=1 to preview.`}
              action={props.onRetry}
              announceAs="alert"
            />
          )}
        </Match>
        <Match when={props.tab === 'document'}>
          <EmptyState
            class="self-stretch"
            title="Choose a document"
            detail="Pick a source in the sidebar, then a document."
          />
        </Match>
        <Match when={props.loading && props.evidence.length === 0}>
          <EmptyState
            class="self-stretch"
            title="Searching your brain"
            detail="Fusing semantic and exact-term evidence…"
            announceAs="status"
            busy
          />
        </Match>
        <Match
          when={
            (props.tab === 'sources' || props.tab === 'timeline') && props.evidence.length === 0
          }
        >
          <EmptyState
            class="self-stretch"
            title="No cited passages"
            detail="This result does not cite any indexed passage."
          />
        </Match>
        <Match when={props.tab === 'timeline'}>
          <Loading fallback={<ResultsLoading />}>
            <TimelineView evidence={props.evidence} onSelect={selectEvidenceByChunkId} />
          </Loading>
        </Match>
        <Match when={props.tab === 'answer'}>
          <Loading fallback={<ResultsLoading />}>
            <Show
              when={props.reflection}
              fallback={
                <AnswerView
                  query={props.query}
                  response={props.answer}
                  evidence={props.evidence}
                  onSelect={(index) => {
                    props.onSelect(index)
                    props.onTabChange('sources')
                  }}
                />
              }
            >
              {(reflection) => <ReflectionView response={reflection()} />}
            </Show>
          </Loading>
        </Match>
        <Match when={active()}>
          <Loading fallback={<EvidenceLoading />}>
            <DocumentView
              active={active()!}
              evidence={props.evidence}
              onSelect={props.onSelect}
              onSelectDocument={props.onSelectDocument}
            />
          </Loading>
        </Match>
      </Switch>
    </div>
  )
}
