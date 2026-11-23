import { ListRow } from '@adea-ai/ui/components/composites/list-row'
import { Tooltip, TooltipContent, TooltipTrigger } from '@adea-ai/ui/components/ui/tooltip'
import { Alert, AlertDescription } from '@adea-ai/ui/components/ui/alert'
import { BookOpen, FileText, History, Link2, Network, Star } from '@lucide/solid'
import {
  createEffect,
  createMemo,
  createSignal,
  For,
  Loading,
  Match,
  Show,
  Switch,
  lazy,
  untrack,
} from 'solid-js'
import { Dynamic, type JSX } from '@solidjs/web'
import {
  Accordion,
  AccordionContent,
  AccordionItem,
  AccordionTrigger,
} from '@adea-ai/ui/components/ui/accordion'
import { cn } from '@adea-ai/ui/lib/utils'
import { AppIcon } from './AppIcon'

import { createLatestAction } from '@adea-ai/ui/lib/async-action'
import { writeClipboardText } from '@adea-ai/ui/lib/clipboard'
import { createExternalLinkOpener } from '@adea-ai/ui/lib/external-link'
import { isDemoMode, isDesktopApp, openDesktopUrl } from '../api/api'
import { isFavoriteDocument, toggleFavoriteDocument } from '../preferences/favoriteDocuments'
import { safeSourceLink } from '../sourceLinks'
import { Badge } from '@adea-ai/ui/components/ui/badge'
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
import { Heading, Text } from '@adea-ai/ui/components/ui/typography'
import {
  Breadcrumb,
  BreadcrumbItem,
  BreadcrumbList,
  BreadcrumbPage,
  BreadcrumbSeparator,
} from '@adea-ai/ui/components/ui/breadcrumb'
import { PanelActions, PanelHeader } from '@adea-ai/ui/components/layout/panel'
import { Separator } from '@adea-ai/ui/components/ui/separator'
import { ScrollArea } from '@adea-ai/ui/components/ui/scroll-area'
import { PropertyList, PropertyTerm, PropertyValue } from '@adea-ai/ui/components/composites/stat'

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
const LazyKnowledgeGraphView = lazy(() => import('./KnowledgeGraphView'))
const DocumentChunks = lazy(() => import('./DocumentChunks'))

function evidenceDocumentId(evidence: Evidence) {
  if (isDemoMode) return evidence.chunk_id.replace(/[^a-f0-9]/gi, '').padEnd(16, '0')
  const id = evidence.chunk_id.split(':', 1)[0]
  return id && /^[0-9a-f]{64}$/i.test(id) ? id : null
}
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

async function openSourceLink(href: string): Promise<void> {
  if (!safeSourceLink(href, { allowLocalFile: true })) throw new Error('unsafe source link')
  // Desktop URL policy is enforced natively. A failure is reported, never retried
  // in a renderer window, which could bypass the configured-root check for file links.
  await openDesktopUrl(href)
}

/** Opens source links through the desktop shell; the browser follows the anchor itself. */
function createSourceLinkOpener() {
  return createExternalLinkOpener({
    open: () => (isDesktopApp ? openSourceLink : undefined),
    failure: 'Cortana could not open the original source.',
  })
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
  // Warm the result views as soon as a search starts, so the answer never waits on the chunk.
  const resultsExpected = createMemo(() =>
    Boolean(props.loading || props.answer || props.reflection)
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
            (props.tab === 'document' && (props.document || props.documentLoading)))
        }
      >
        <Alert variant="destructive" role="alert" class="m-3 w-auto">
          <AlertDescription>
            {error()}
            <ActionButton
              tooltip="Retry the failed request"
              variant="outline"
              size="sm"
              type="button"
              onClick={props.onRetry}
            >
              Try again
            </ActionButton>
          </AlertDescription>
        </Alert>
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
          <DocumentView
            active={active()!}
            evidence={props.evidence}
            onSelect={props.onSelect}
            onSelectDocument={props.onSelectDocument}
          />
        </Match>
      </Switch>
    </div>
  )
}

function SourceLinkError() {
  return (
    <div class="mx-7 mt-3.5">
      <Alert variant="warning" role="alert">
        <AlertDescription>
          Cortana could not open the original source. Check that the source app is installed and try
          again.
        </AlertDescription>
      </Alert>
    </div>
  )
}

/** The favorite toggle and the original-source link both document views carry. */
function DocumentActions(props: {
  id: string
  uri?: string | null
  opener: ReturnType<typeof createSourceLinkOpener>
}) {
  // Follows the stored flag for each document; a toggle overrides it until the id changes.
  const [favorite, setFavorite] = createSignal(() => isFavoriteDocument(props.id))
  const sourceHref = () =>
    props.uri ? safeSourceLink(props.uri, { allowLocalFile: isDesktopApp }) : null
  return (
    <>
      <ActionButton
        variant="ghost"
        size="icon-sm"
        type="button"
        aria-label={favorite() ? 'Remove favorite' : 'Add favorite'}
        aria-pressed={favorite() ? 'true' : 'false'}
        tooltip={favorite() ? 'Remove favorite' : 'Add favorite'}
        onClick={() => setFavorite(toggleFavoriteDocument(props.id))}
      >
        <Star fill={favorite() ? 'currentColor' : 'none'} aria-hidden="true" />
      </ActionButton>
      <Show when={sourceHref()}>
        {(href) => (
          <ActionButton
            as="a"
            variant="ghost"
            size="icon-sm"
            tooltip="Open original source"
            href={href()}
            target={isDesktopApp ? undefined : '_blank'}
            rel={isDesktopApp ? undefined : 'noreferrer'}
            aria-label="Open original source"
            onClick={(event: MouseEvent) => props.opener.onClick(href())(event)}
          >
            <Link2 aria-hidden="true" />
          </ActionButton>
        )}
      </Show>
    </>
  )
}

function BrainDocumentView(props: {
  document: BrainDocument
  citedChunk?: string
  /** The next document is loading; this one is about to be replaced. */
  busy?: boolean
  onSelectDocument: (id: string) => void
}) {
  const sourceOpener = createSourceLinkOpener()
  const [copyStatus, setCopyStatus] = createSignal('')
  const latestCopy = createLatestAction()

  // Another document drops the previous one's copy and open feedback.
  createEffect(
    () => props.document.id,
    () => {
      latestCopy.invalidate()
      sourceOpener.reset()
      setCopyStatus('')
    },
    { defer: true }
  )

  const metadata = () => Object.entries(props.document.metadata).slice(0, 24)
  const copyDocumentValue = async (value: string, success: string) => {
    setCopyStatus('')
    const outcome = await latestCopy.run(() => writeClipboardText(value))
    if (outcome.status === 'done') setCopyStatus(success)
    else if (outcome.status === 'failed') setCopyStatus('Copy failed. Select the text and copy it.')
  }
  return (
    <article
      class={cn('document canonical-document transition-opacity delay-150', {
        'opacity-60': props.busy,
      })}
      aria-busy={props.busy ? 'true' : undefined}
    >
      <DocumentPathBar
        segments={['Brain', props.document.project, props.document.source]}
        title={props.document.title}
      >
        <DocumentActions id={props.document.id} uri={props.document.uri} opener={sourceOpener} />
      </DocumentPathBar>
      <Show when={sourceOpener.error()}>
        <SourceLinkError />
      </Show>
      <div class="document-grid">
        <div>
          <div class="flex flex-col gap-2">
            <Heading size="title">{props.document.title}</Heading>
            <Text variant="caption" tone="muted" as="p">
              {props.document.project} · {props.document.source} ·{' '}
              {new Date(props.document.updated_at).toLocaleString()} · {props.document.chunk_count}{' '}
              indexed chunks
            </Text>
          </div>
          <div class="document-labels" aria-label="Document security and provenance">
            <Badge variant="outline">Workspace: {props.document.project}</Badge>
            <Badge variant="outline">Source ID: {props.document.source_id}</Badge>
            <For each={props.document.acl.length ? props.document.acl : ['public']}>
              {(label) => <Badge variant="outline">ACL: {label}</Badge>}
            </For>
          </div>
          <div class="document-copy-actions" role="group" aria-label="Document copy actions">
            <ActionButton
              tooltip="Copy content"
              variant="ghost"
              size="sm"
              onClick={() =>
                void copyDocumentValue(props.document.content, 'Canonical content copied.')
              }
            >
              Copy content
            </ActionButton>
            <ActionButton
              tooltip="Copy citation"
              variant="ghost"
              size="sm"
              onClick={() =>
                void copyDocumentValue(
                  `${props.document.title} — ${props.document.source}:${props.document.source_id} (${props.document.updated_at})${props.document.uri ? ` ${props.document.uri}` : ''}`,
                  'Citation copied.'
                )
              }
            >
              Copy citation
            </ActionButton>
            <span role="status" aria-live="polite" class="document-copy-status">
              {copyStatus()}
            </span>
          </div>
          <Separator class="my-6" />
          <div class="canonical-content">
            <For each={props.document.content.split(/\n{2,}/)}>
              {(paragraph) => <Text>{paragraph}</Text>}
            </For>
          </div>
          <Show when={props.document.truncated}>
            <Alert variant="warning">
              <AlertDescription>
                This unusually large document was safely truncated at the desktop display limit.
                Open the original source for the complete content.
              </AlertDescription>
            </Alert>
          </Show>
          <Show when={props.document.chunk_count > 0}>
            <Loading fallback={<p role="status">Loading chunk explorer…</p>}>
              <DocumentChunks
                id={props.document.id}
                updatedAt={props.document.updated_at}
                citedChunk={props.citedChunk}
              />
            </Loading>
          </Show>
          <Show when={props.document.backlinks.length > 0 || props.document.surrounding.length > 0}>
            <div class="document-relations">
              <Show when={props.document.backlinks.length > 0}>
                <section class="flex min-w-0 flex-col gap-1">
                  <Heading as="h2" size="subsection">
                    Backlinks
                  </Heading>
                  <For each={props.document.backlinks}>
                    {(related) => (
                      <ListRow
                        as="button"
                        tooltip={`Open related document: ${related.title}`}
                        onClick={() => props.onSelectDocument(related.id)}
                        leading={<Link2 size={14} aria-hidden="true" />}
                        trailing={related.source}
                        class="w-full text-left"
                      >
                        {related.title}
                      </ListRow>
                    )}
                  </For>
                </section>
              </Show>
              <Show when={props.document.surrounding.length > 0}>
                <section class="flex min-w-0 flex-col gap-1">
                  <Heading as="h2" size="subsection">
                    Surrounding documents
                  </Heading>
                  <For each={props.document.surrounding}>
                    {(related) => (
                      <ListRow
                        as="button"
                        tooltip={`Open related document: ${related.title}`}
                        onClick={() => props.onSelectDocument(related.id)}
                        leading={<FileText size={14} aria-hidden="true" />}
                        trailing={new Date(related.updated_at).toLocaleDateString()}
                        class="w-full text-left"
                      >
                        {related.title}
                      </ListRow>
                    )}
                  </For>
                </section>
              </Show>
            </div>
          </Show>
        </div>
        <aside class="document-outline">
          <Text variant="label" as="p">
            Indexed document
          </Text>
          <Text variant="caption" tone="muted" as="p">
            {props.document.content_chars.toLocaleString()} characters
          </Text>
          <Text variant="caption" tone="muted" as="p">
            {props.document.chunk_count.toLocaleString()} retrieval chunks
          </Text>
          <Text variant="caption" tone="muted" as="p">
            {props.document.source}
          </Text>
          <Text variant="caption" tone="muted" as="p" title={props.document.source_id}>
            {props.document.source_id}
          </Text>
          <Show when={metadata().length > 0}>
            <Accordion collapsible class="document-metadata">
              <AccordionItem value="details">
                <AccordionTrigger>Metadata ({metadata().length})</AccordionTrigger>
                <AccordionContent>
                  <ScrollArea class="max-h-65" aria-label="Document metadata">
                    <PropertyList class="grid-cols-1">
                      <For each={metadata()}>
                        {([key, value]) => (
                          <>
                            <PropertyTerm>{key}</PropertyTerm>
                            <PropertyValue>{formatMetadata(value)}</PropertyValue>
                          </>
                        )}
                      </For>
                    </PropertyList>
                  </ScrollArea>
                </AccordionContent>
              </AccordionItem>
            </Accordion>
          </Show>
          <BookOpen size={56} class="document-outline-icon" aria-hidden="true" />
          <Text variant="caption" tone="muted" as="p" class="document-outline-note">
            Canonical content protected by workspace ACLs
          </Text>
        </aside>
      </div>
    </article>
  )
}

function DocumentPathBar(props: { segments: string[]; title: string; children: JSX.Element }) {
  return (
    <PanelHeader>
      <Breadcrumb aria-label="Document path" class="min-w-0 flex-1">
        <BreadcrumbList class="flex-nowrap">
          <For each={props.segments}>
            {(segment) => (
              <>
                <BreadcrumbItem class="max-[780px]:hidden">{segment}</BreadcrumbItem>
                <BreadcrumbSeparator class="max-[780px]:hidden" />
              </>
            )}
          </For>
          <BreadcrumbItem class="min-w-0">
            <BreadcrumbPage class="min-w-0">
              <span class="block truncate">{props.title}</span>
            </BreadcrumbPage>
          </BreadcrumbItem>
        </BreadcrumbList>
      </Breadcrumb>
      <PanelActions>{props.children}</PanelActions>
    </PanelHeader>
  )
}

function formatMetadata(value: unknown) {
  if (value === null) return 'null'
  if (typeof value === 'string') return value
  if (typeof value === 'number' || typeof value === 'boolean') return String(value)
  const serialized = JSON.stringify(value)
  return serialized.length > 300 ? `${serialized.slice(0, 297)}…` : serialized
}

function DocumentView(props: {
  active: Evidence
  evidence: Evidence[]
  onSelect: (index: number) => void
  onSelectDocument: (id: string) => void
}) {
  const sourceOpener = createSourceLinkOpener()

  // Another passage drops the previous one's open feedback.
  createEffect(
    () => props.active.chunk_id,
    () => {
      sourceOpener.reset()
    },
    { defer: true }
  )

  return (
    <article class="document">
      <DocumentPathBar segments={['Brain', props.active.source]} title={props.active.title}>
        <DocumentActions id={props.active.chunk_id} uri={props.active.uri} opener={sourceOpener} />
      </DocumentPathBar>
      <div class="document-grid">
        <div>
          <div class="flex flex-col gap-2">
            <Heading size="title">{props.active.title}</Heading>
            <Text variant="caption" tone="muted" as="p">
              Retrieved from {props.active.source} ·{' '}
              {new Date(props.active.updated_at).toLocaleString()}
            </Text>
          </div>
          <Separator class="my-6" />
          <div id="passage" class="canonical-content">
            <For each={props.active.content.split(/\n{2,}/)}>
              {(paragraph) => <Text>{paragraph}</Text>}
            </For>
          </div>
          <Show when={evidenceDocumentId(props.active)}>
            {(id) => (
              <ActionButton
                size="sm"
                variant="secondary"
                tooltip="Open this cited passage in its indexed document"
                onClick={() => props.onSelectDocument(id())}
              >
                Open indexed document
              </ActionButton>
            )}
          </Show>
          <div id="related" class="evidence-footer">
            <Heading as="h2" size="subsection">
              Related evidence
            </Heading>
            <div class="evidence-footer-list">
              <For each={props.evidence.slice(0, 6)}>
                {(item, index) => (
                  <ListRow
                    as="button"
                    type="button"
                    tooltip={`Inspect retrieved evidence: ${item.title}`}
                    onClick={() => props.onSelect(index())}
                    leading={<span>{index() + 1}</span>}
                    class="w-full text-left"
                  >
                    {item.title}
                  </ListRow>
                )}
              </For>
            </div>
          </div>
        </div>
        <aside class="document-outline">
          <Text variant="label" as="p">
            In this evidence
          </Text>
          <div class="flex flex-col items-start gap-1">
            <ActionButton
              as="a"
              variant="link"
              size="xs"
              href="#passage"
              tooltip="Jump to the retrieved passage in this evidence."
              class="justify-start"
            >
              Retrieved passage
            </ActionButton>
            <ActionButton
              as="a"
              variant="link"
              size="xs"
              href="#related"
              tooltip="Jump to related evidence for this result."
              class="justify-start"
            >
              Related evidence
            </ActionButton>
          </div>
          <Network size={56} class="document-outline-icon" aria-hidden="true" />
          <Text variant="caption" tone="muted" as="p" class="document-outline-note">
            {props.evidence.length} linked results
          </Text>
        </aside>
      </div>
      <Show when={sourceOpener.error()}>
        <SourceLinkError />
      </Show>
    </article>
  )
}
