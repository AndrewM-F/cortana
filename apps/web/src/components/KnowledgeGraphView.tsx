import { Tooltip, TooltipContent, TooltipTrigger } from '@adea-ai/ui/components/ui/tooltip'
import { Database, FileText, FolderTree, Network, Orbit, Search } from '@lucide/solid'
import { createMemo, createProjection, createSignal, For, Match, Show, Switch } from 'solid-js'

import {
  ActionButton as Button,
  ActionButton as WorkspaceButton,
} from '@adea-ai/ui/components/composites/action-button'
import { EmptyState } from '@adea-ai/ui/components/ui/empty'
import { Card, CardContent } from '@adea-ai/ui/components/ui/card'
import {
  DetailPanelBody,
  DetailPanelField,
  DetailPanelHeader,
  DetailPanelSection,
} from '@adea-ai/ui/components/ui/detail-panel'
import { Text } from '@adea-ai/ui/components/ui/typography'
import { OrbitItem, OrbitLayout } from '@adea-ai/ui/components/layout/orbit-layout'
import { createMediaQuery, DEFAULT_NARROW_QUERY } from '@adea-ai/app-framework/app-utilities'
import { InputGroup, InputGroupAddon, InputGroupInput } from '@adea-ai/ui/components/ui/input-group'
import { NativeSelect } from '@adea-ai/ui/components/ui/native-select'
import { ToggleGroup, ToggleGroupItem } from '@adea-ai/ui/components/ui/toggle-group'
import { graphEdgeKindOptions } from '../graphEdgeKinds'
import GraphMap from './GraphMap'
import type { BrainGraphNode, BrainGraphPage, Evidence } from '../types'

type GraphNodeLike =
  | BrainGraphNode
  | {
      id: string
      kind: 'document'
      label: string
      project: string
      source: string | null
      document_id: null
    }

export default function KnowledgeGraphView(props: {
  graph: BrainGraphPage | null
  graphLoading: boolean
  graphAppendLoading: boolean
  graphPaginationReady?: boolean
  graphError: string
  onRetry?: () => void
  onLoadMore?: () => void
  evidence: Evidence[]
  onSelect?: (chunkId: string) => void
  onSelectDocument: (id: string) => void
  onFocusGraphNode?: (node: BrainGraphNode) => void
  graphFocused: boolean
  onResetGraphFocus?: () => void
  graphEdgeKind: BrainGraphPage['edges'][number]['kind'] | 'all'
  onGraphEdgeKindChange?: (kind: BrainGraphPage['edges'][number]['kind'] | 'all') => void
  graphOrigin: NonNullable<BrainGraphPage['edges'][number]['origin']> | 'all'
  onGraphOriginChange?: (
    origin: NonNullable<BrainGraphPage['edges'][number]['origin']> | 'all'
  ) => void
  graphCanGoBack: boolean
  graphCanGoForward: boolean
  onGraphBack?: () => void
  onGraphForward?: () => void
  graphMinConfidence: number | null
  onGraphMinConfidenceChange?: (confidence: number | null) => void
}) {
  const compactGraph = createMediaQuery(DEFAULT_NARROW_QUERY)
  // The select wrapper is owned by NativeSelect, so the toolbar cell sizes it:
  // a grid cell stretches the wrapper and the select fills it.
  const selectCell = () => (compactGraph() ? 'grid min-w-35 flex-1' : 'grid max-w-42.5 min-w-0')
  const edgeKindOptions = () => graphEdgeKindOptions(props.graph?.derivation?.enabled_edge_kinds)
  const [filter, setFilter] = createSignal('')
  const [kindFilter, setKindFilter] = createSignal<BrainGraphNode['kind'] | 'all'>('all')
  // Orbit shows a bounded window of node buttons; map draws every loaded page.
  const [layoutMode, setLayoutMode] = createSignal<'orbit' | 'map'>('orbit')
  const showMap = () => layoutMode() === 'map' && !compactGraph() && !usingEvidenceFallback()
  const usingEvidenceFallback = () => props.graph === null
  // A plain accessor, not an inline ternary: the compiler wraps a conditional
  // prop in a memo, and NativeSelect reads its value inside onSettled, where
  // creating one throws in dev builds (PRIMITIVE_IN_FORBIDDEN_SCOPE).
  const minConfidenceValue = () =>
    props.graphMinConfidence == null ? 'all' : String(props.graphMinConfidence)
  const graphNodes = createMemo<BrainGraphNode[]>(
    () =>
      props.graph?.nodes ??
      props.evidence.slice(0, 8).map((item) => ({
        id: item.chunk_id,
        kind: 'document' as const,
        label: item.title,
        project: '',
        source: item.source,
        document_id: null,
      }))
  )
  const normalizedFilter = createMemo(() => filter().trim().toLocaleLowerCase())
  const searching = createMemo(() => normalizedFilter() !== '')
  // Capture fields once per graph revision while a text filter is active.
  // Normalize each field only if a query reaches it, and keep fields separate
  // so a query cannot match across field boundaries.
  const searchableNodes = createMemo(() =>
    searching()
      ? graphNodes().map((node) => ({
          node,
          fields: [node.label, node.project, node.source ?? '', node.kind],
          normalized: [] as (string | undefined)[],
        }))
      : []
  )
  const filtered = () => normalizedFilter() !== '' || kindFilter() !== 'all'
  const clearFilters = () => {
    setFilter('')
    setKindFilter('all')
  }
  const filteredNodes = createMemo(() => {
    const query = normalizedFilter()
    const kind = kindFilter()
    if (!query) return graphNodes().filter((node) => kind === 'all' || node.kind === kind)
    const matches: BrainGraphNode[] = []
    for (const { node, fields, normalized } of searchableNodes()) {
      if (kind !== 'all' && node.kind !== kind) continue
      for (let index = 0; index < fields.length; index++) {
        const value = (normalized[index] ??= fields[index]!.toLocaleLowerCase())
        if (!value.includes(query)) continue
        matches.push(node)
        break
      }
    }
    return matches
  })
  // A new filter starts the window over at the first twelve nodes.
  const [visibleCount, setVisibleCount] = createSignal(() => {
    kindFilter()
    normalizedFilter()
    return 12
  })
  // Revalidation can reorder nodes even when the set is unchanged; keying the
  // reset on nodes[0] cleared an active selection mid-interaction. Only drop
  // the selection when the selected node actually leaves the filtered set.
  const [selectedNodeId, setSelectedNodeId] = createSignal<string | null>((selected) =>
    selected && !usingEvidenceFallback() && filteredNodes().some((node) => node.id === selected)
      ? selected
      : null
  )
  // The graph revalidates (SWR) while a node may be focused or selected, and
  // every fetch returns fresh node objects. Reconcile by id so an unchanged
  // revalidation keeps row identity; a rebuilt button would drop focus and
  // lose the pending keyboard activation. A projection follows the filter in
  // the same update, so the empty states can read it without a one-tick lag.
  const stableNodes = createProjection<GraphNodeLike[]>(() => filteredNodes(), [], { key: 'id' })
  const nothingToShow = () => filteredNodes().length === 0
  const nodes = createMemo((): GraphNodeLike[] => stableNodes.slice(0, visibleCount()))
  const visibleNodeIds = createMemo(() => new Set(nodes().map((node) => node.id)))
  const visibleEdges = createMemo(() => {
    if (!props.graph || usingEvidenceFallback()) return []
    const ids = visibleNodeIds()
    return props.graph.edges.filter((edge) => ids.has(edge.target) || ids.has(edge.source))
  })
  const visibleEdgeTargets = createMemo(() => new Set(visibleEdges().map((edge) => edge.target)))
  // Search the full filtered set rather than the visible slice: a revalidation
  // reorder can push the selected node past the window without removing it.
  const activeGraphNode = createMemo(() => {
    const selected = selectedNodeId()
    return selected === null || usingEvidenceFallback()
      ? null
      : (filteredNodes().find((node) => node.id === selected) ?? null)
  })
  const selectedEdges = createMemo(() => {
    const active = activeGraphNode()
    // Every loaded edge, not the orbit window's: the map selects any node, and
    // a link to a node outside the window is still a link of the selected one.
    return active
      ? (props.graph?.edges ?? []).filter(
          (edge) => edge.source === active.id || edge.target === active.id
        )
      : []
  })

  // The map draws a link only when both of its nodes pass the filter.
  const mapLinkCount = createMemo(() => {
    if (!showMap() || !props.graph) return 0
    if (!filtered()) return props.graph.edges.length
    const ids = new Set(filteredNodes().map((node) => node.id))
    return props.graph.edges.filter((edge) => ids.has(edge.source) && ids.has(edge.target)).length
  })

  // The orbit window would hide a newly loaded page behind the nodes it already
  // leaves out, so loading more also shows more.
  const loadMore = () => {
    if (!showMap()) setVisibleCount((count) => count + 12)
    props.onLoadMore?.()
  }

  const activateNode = (node: GraphNodeLike) => {
    setSelectedNodeId(node.id)
    if (node.document_id) return
    if (node.kind === 'workspace' || node.kind === 'source') {
      props.onFocusGraphNode?.(node as BrainGraphNode)
      return
    }
    // The API-backed graph uses workspace/source nodes for navigation,
    // while the offline evidence fallback uses chunk IDs. Preserve the
    // fallback's evidence selection without passing synthetic graph IDs
    // into the workspace/source focus handler.
    props.onSelect?.(node.id)
  }

  return (
    <>
      <h1 class="sr-only">Graph</h1>
      <Switch>
        <Match when={props.graphLoading && nodes().length === 0 && !filtered()}>
          <EmptyState
            class="m-4 min-h-64 self-stretch"
            headingLevel={2}
            icon={<Search aria-hidden="true" />}
            busy
            title="Loading knowledge graph"
            detail="Mapping indexed workspaces and documents…"
            announceAs="status"
          />
        </Match>
        <Match when={props.graphError && nodes().length === 0 && !filtered()}>
          <EmptyState
            class="m-4 min-h-64 self-stretch"
            headingLevel={2}
            icon={<Search aria-hidden="true" />}
            title="Graph unavailable"
            detail={props.graphError}
            action={props.onRetry}
            announceAs="alert"
          />
        </Match>
        <Match when={!props.graphLoading && nothingToShow() && !filtered()}>
          <EmptyState
            class="m-4 min-h-64 self-stretch"
            headingLevel={2}
            icon={<Search aria-hidden="true" />}
            title="No graph data"
            detail="Index a source to build linked workspace nodes."
          />
        </Match>
        <Match when>
          <div
            class="graph-view"
            data-compact={compactGraph() ? 'true' : undefined}
            data-selected={activeGraphNode() ? 'true' : undefined}
            data-layout={showMap() ? 'map' : 'orbit'}
          >
            <Show when={showMap() && props.graph}>
              {(graph) => (
                <GraphMap
                  nodes={filteredNodes()}
                  edges={graph().edges}
                  selectedId={selectedNodeId()}
                  onSelect={activateNode}
                />
              )}
            </Show>
            <Show when={!showMap() && !compactGraph() && visibleEdges().length > 0}>
              <svg class="graph-links" viewBox="0 0 100 100" aria-hidden="true">
                <For each={nodes()}>
                  {(node, index) => (
                    <Show when={visibleEdgeTargets().has(node.id)}>
                      <line
                        class="graph-link"
                        x1="50"
                        y1="50"
                        x2={
                          50 + 31 * Math.cos((index() / Math.max(nodes().length, 1)) * Math.PI * 2)
                        }
                        y2={
                          50 + 31 * Math.sin((index() / Math.max(nodes().length, 1)) * Math.PI * 2)
                        }
                      />
                    </Show>
                  )}
                </For>
              </svg>
            </Show>
            <Show when={!showMap() && !compactGraph() && !nothingToShow()}>
              <div class="graph-center">
                <img src="/app-icon.svg" alt="" width="24" height="24" aria-hidden="true" />
              </div>
            </Show>
            <div class="graph-controls">
              <Card size="sm" class="graph-toolbar" role="search">
                <CardContent>
                  <div class="flex flex-wrap items-center gap-2">
                    <InputGroup size="sm" class="graph-search">
                      <InputGroupAddon>
                        <Search aria-hidden="true" />
                      </InputGroupAddon>
                      <InputGroupInput
                        type="search"
                        aria-label="Filter graph nodes"
                        placeholder="Filter nodes…"
                        value={filter()}
                        onInput={(event) => setFilter(event.target.value)}
                      />
                    </InputGroup>
                    <Show when={filter()}>
                      <WorkspaceButton
                        tooltip="Clear the graph node filter"
                        variant="ghost"
                        size="sm"
                        type="button"
                        onClick={() => setFilter('')}
                      >
                        Clear
                      </WorkspaceButton>
                    </Show>
                    <div class={selectCell()}>
                      <NativeSelect
                        size="sm"
                        class="w-full"
                        aria-label="Filter graph relationships"
                        value={props.graphEdgeKind}
                        onChange={(event) =>
                          props.onGraphEdgeKindChange?.(
                            event.target.value as BrainGraphPage['edges'][number]['kind'] | 'all'
                          )
                        }
                        options={[
                          { value: 'all', label: 'All relationships' },
                          ...edgeKindOptions().map((kind) => ({ value: kind, label: kind })),
                        ]}
                      />
                    </div>
                    <div class={selectCell()}>
                      <NativeSelect
                        size="sm"
                        class="w-full"
                        aria-label="Filter graph relationship origin"
                        value={props.graphOrigin}
                        onChange={(event) =>
                          props.onGraphOriginChange?.(
                            event.target.value as
                              | NonNullable<BrainGraphPage['edges'][number]['origin']>
                              | 'all'
                          )
                        }
                        options={[
                          { value: 'all', label: 'All origins' },
                          { value: 'explicit', label: 'Explicit' },
                          { value: 'derived', label: 'Derived' },
                          { value: 'inferred', label: 'Inferred' },
                        ]}
                      />
                    </div>
                    <div class={selectCell()}>
                      <NativeSelect
                        size="sm"
                        class="w-full"
                        aria-label="Filter graph minimum confidence"
                        value={minConfidenceValue()}
                        onChange={(event) =>
                          props.onGraphMinConfidenceChange?.(
                            event.target.value === 'all' ? null : Number(event.target.value)
                          )
                        }
                        options={[
                          { value: 'all', label: 'Any confidence' },
                          { value: '0.5', label: '50% or higher' },
                          { value: '0.75', label: '75% or higher' },
                          { value: '0.9', label: '90% or higher' },
                        ]}
                      />
                    </div>
                  </div>
                </CardContent>
              </Card>
              <Show when={props.graph && !usingEvidenceFallback()}>
                <ToggleGroup
                  class="max-w-full flex-wrap"
                  aria-label="Filter graph node types"
                  value={kindFilter()}
                  onChange={(value: string | null) =>
                    value && setKindFilter(value as BrainGraphNode['kind'] | 'all')
                  }
                >
                  <For each={['all', 'workspace', 'source', 'document'] as const}>
                    {(kind) => (
                      <Tooltip>
                        <TooltipTrigger
                          as={ToggleGroupItem}
                          value={kind}
                          size="xs"
                          variant="outline"
                        >
                          {kind === 'all'
                            ? 'All'
                            : kind === 'workspace'
                              ? 'Workspaces'
                              : kind === 'source'
                                ? 'Sources'
                                : 'Documents'}
                        </TooltipTrigger>
                        <TooltipContent>
                          {kind === 'all' ? 'Show every graph node type' : `Show ${kind} nodes`}
                        </TooltipContent>
                      </Tooltip>
                    )}
                  </For>
                </ToggleGroup>
              </Show>
              <Show when={props.graph && !usingEvidenceFallback() && !compactGraph()}>
                <ToggleGroup
                  aria-label="Graph layout"
                  value={layoutMode()}
                  onChange={(value: string | null) =>
                    value && setLayoutMode(value as 'orbit' | 'map')
                  }
                >
                  <Tooltip>
                    <TooltipTrigger
                      as={ToggleGroupItem}
                      value="orbit"
                      size="xs"
                      variant="outline"
                      aria-label="Orbit layout"
                    >
                      <Orbit aria-hidden="true" />
                    </TooltipTrigger>
                    <TooltipContent>Orbit layout</TooltipContent>
                  </Tooltip>
                  <Tooltip>
                    <TooltipTrigger
                      as={ToggleGroupItem}
                      value="map"
                      size="xs"
                      variant="outline"
                      aria-label="Map layout"
                    >
                      <Network aria-hidden="true" />
                    </TooltipTrigger>
                    <TooltipContent>Map of every loaded node</TooltipContent>
                  </Tooltip>
                </ToggleGroup>
              </Show>
              <div class="graph-summary" role="status">
                <span>
                  {showMap()
                    ? `${filteredNodes().length} node${filteredNodes().length === 1 ? '' : 's'} · ${mapLinkCount()} link${mapLinkCount() === 1 ? '' : 's'}`
                    : props.graph && !usingEvidenceFallback()
                      ? graphNodes().every((node) => node.kind === 'document')
                        ? `Showing ${nodes().length} of ${filteredNodes().length}${normalizedFilter() ? ` matching ${graphNodes().length}` : ''} document${filteredNodes().length === 1 ? '' : 's'} · ${visibleEdges().length} link${visibleEdges().length === 1 ? '' : 's'}`
                        : `Showing ${nodes().length} of ${filteredNodes().length}${normalizedFilter() ? ` matching ${graphNodes().length}` : ''} node${filteredNodes().length === 1 ? '' : 's'} · ${visibleEdges().length} link${visibleEdges().length === 1 ? '' : 's'}`
                      : props.graphLoading
                        ? 'Loading indexed graph…'
                        : 'Retrieved evidence'}
                  {props.graphError ? ` · ${props.graphError}` : ''}
                </span>
              </div>
            </div>
            <Show when={props.graphError && props.onRetry}>
              <div class="graph-overlay-actions">
                <WorkspaceButton
                  tooltip="Retry graph"
                  variant="ghost"
                  size="sm"
                  type="button"
                  onClick={props.onRetry}
                >
                  Retry graph
                </WorkspaceButton>
              </div>
            </Show>
            <Show when={props.graphFocused || props.graphCanGoBack || props.graphCanGoForward}>
              <div class="graph-overlay-actions">
                <WorkspaceButton
                  tooltip={
                    props.graphCanGoBack
                      ? 'Return to the previous graph view'
                      : 'No previous graph view'
                  }
                  variant="ghost"
                  size="sm"
                  type="button"
                  disabled={!props.graphCanGoBack}
                  onClick={props.onGraphBack}
                >
                  Back
                </WorkspaceButton>
                <WorkspaceButton
                  tooltip={
                    props.graphCanGoForward ? 'Return to the next graph view' : 'No next graph view'
                  }
                  variant="ghost"
                  size="sm"
                  type="button"
                  disabled={!props.graphCanGoForward}
                  onClick={props.onGraphForward}
                >
                  Forward
                </WorkspaceButton>
                <Show when={props.graphFocused && props.onResetGraphFocus}>
                  <WorkspaceButton
                    tooltip="Return to graph overview"
                    variant="secondary"
                    size="sm"
                    type="button"
                    onClick={props.onResetGraphFocus}
                  >
                    Return to graph overview
                  </WorkspaceButton>
                </Show>
              </div>
            </Show>
            <Show when={props.graph?.next_cursor && props.onLoadMore}>
              <Card size="sm" class="graph-pagination">
                <CardContent>
                  <div class="flex flex-wrap items-center gap-2">
                    <WorkspaceButton
                      tooltip={
                        props.graphPaginationReady === false
                          ? 'Refresh the graph before loading more nodes.'
                          : 'Load the next page of nodes in this graph.'
                      }
                      variant="secondary"
                      size="sm"
                      onClick={loadMore}
                      disabled={props.graphAppendLoading || props.graphPaginationReady === false}
                    >
                      {props.graphAppendLoading
                        ? 'Loading more nodes…'
                        : props.graphPaginationReady === false
                          ? 'Refresh graph to continue'
                          : 'Load more nodes'}
                    </WorkspaceButton>
                    <span>
                      {props.graphPaginationReady === false
                        ? props.graphError
                          ? 'Retry the graph to refresh page tokens before loading more.'
                          : 'Refreshing graph pages before loading more.'
                        : 'More nodes remain outside this bounded view.'}
                    </span>
                  </div>
                </CardContent>
              </Card>
            </Show>
            <Show
              when={
                !showMap() && !props.graph?.next_cursor && filteredNodes().length > visibleCount()
              }
            >
              <Card size="sm" class="graph-pagination">
                <CardContent>
                  <div class="flex flex-wrap items-center gap-2">
                    <WorkspaceButton
                      tooltip="Show more nodes"
                      variant="secondary"
                      size="sm"
                      onClick={() =>
                        setVisibleCount((count) => Math.min(count + 12, filteredNodes().length))
                      }
                    >
                      Show more nodes
                    </WorkspaceButton>
                    <span>Showing a bounded window for responsive rendering.</span>
                  </div>
                </CardContent>
              </Card>
            </Show>
            <OrbitLayout
              radius="clamp(110px, 20vw, 300px)"
              mode={compactGraph() ? 'flow' : 'radial'}
              class={
                compactGraph()
                  ? 'grid-cols-1 sm:grid-cols-2'
                  : 'absolute inset-0 pointer-events-none'
              }
            >
              {/* Map draws every node itself; the orbit buttons stay out of it. */}
              <For each={showMap() ? [] : nodes()}>
                {(node, index) => (
                  <OrbitItem
                    index={index()}
                    count={nodes().length}
                    class="graph-node pointer-events-auto"
                    data-kind={node.kind}
                  >
                    <Button
                      variant={selectedNodeId() === node.id ? 'default' : 'outline'}
                      size="lg"
                      type="button"
                      aria-pressed={selectedNodeId() === node.id ? 'true' : 'false'}
                      aria-label={`${node.document_id ? 'Open document' : node.kind === 'workspace' ? 'Focus workspace' : node.kind === 'source' ? 'Focus source' : 'Open evidence'}: ${node.label}`}
                      tooltip={
                        node.document_id
                          ? 'Open document'
                          : node.kind === 'workspace'
                            ? 'Focus workspace'
                            : node.kind === 'source'
                              ? 'Focus source'
                              : 'Open retrieved evidence'
                      }
                      class="w-full"
                      onClick={() => activateNode(node)}
                    >
                      {node.kind === 'workspace' ? (
                        <FolderTree size={17} aria-hidden="true" />
                      ) : node.kind === 'source' ? (
                        <Database size={17} aria-hidden="true" />
                      ) : (
                        <FileText size={17} aria-hidden="true" />
                      )}
                      <span class="graph-node-label">{node.label}</span>
                    </Button>
                  </OrbitItem>
                )}
              </For>
            </OrbitLayout>
            <Show when={nothingToShow()}>
              <EmptyState
                headingLevel={2}
                class={compactGraph() ? '' : 'absolute inset-x-0 top-48 bottom-0'}
                icon={<Search aria-hidden="true" />}
                title="No matching graph nodes"
                detail="Try a workspace, source, or document name."
                action={clearFilters}
                actionLabel="Clear filter"
                actionTooltip="Clear the graph node filter"
              />
            </Show>
            <Show when={activeGraphNode()}>
              {(selectedNode) => (
                <Card
                  size="flush"
                  role="complementary"
                  class="graph-selection"
                  aria-label="Selected graph node"
                  aria-live="polite"
                >
                  <DetailPanelHeader
                    eyebrow={
                      selectedNode().kind === 'workspace'
                        ? 'Workspace'
                        : selectedNode().kind === 'source'
                          ? 'Source'
                          : 'Document'
                    }
                    title={selectedNode().label}
                  />
                  <DetailPanelBody>
                    <div class="flex flex-col gap-4">
                      <DetailPanelSection title="Node">
                        <Show when={selectedNode().kind !== 'workspace'}>
                          <DetailPanelField
                            name="Workspace"
                            value={selectedNode().project || 'Unscoped'}
                            muted={!selectedNode().project}
                          />
                        </Show>
                        <Show when={selectedNode().kind === 'document'}>
                          <DetailPanelField
                            name="Source"
                            value={selectedNode().source || 'Unknown source'}
                            muted={!selectedNode().source}
                          />
                        </Show>
                        <DetailPanelField
                          name="Related links"
                          value={String(selectedEdges().length)}
                        />
                      </DetailPanelSection>
                      <Show when={selectedEdges().length > 0}>
                        <div class="flex flex-col gap-2">
                          <Text as="h3" variant="overline">
                            Relationships
                          </Text>
                          <ul class="flex flex-col gap-2">
                            <For each={selectedEdges()}>
                              {(edge) => (
                                <li class="flex flex-col gap-0.5">
                                  <Text variant="label">
                                    {edge.kind === 'contains'
                                      ? 'Contained by its workspace or source'
                                      : edge.kind}
                                  </Text>
                                  <Show when={edge.origin}>
                                    <Text variant="caption" tone="muted">
                                      {edge.origin === 'inferred'
                                        ? `Inferred relationship${edge.confidence == null ? '' : ` · ${Math.round(edge.confidence * 100)}% confidence`}`
                                        : `${edge.origin![0].toUpperCase()}${edge.origin!.slice(1)} relationship`}
                                      {edge.support
                                        ? ` · ${edge.support.record_ids.length} supporting record${edge.support.record_ids.length === 1 ? '' : 's'}`
                                        : ''}
                                      {edge.citation_authority
                                        ? ' · citation-capable'
                                        : ' · not citation evidence'}
                                    </Text>
                                  </Show>
                                </li>
                              )}
                            </For>
                          </ul>
                        </div>
                      </Show>
                      <Show when={selectedNode().document_id}>
                        <div class="flex flex-wrap items-center gap-2">
                          <WorkspaceButton
                            tooltip="Open document"
                            variant="secondary"
                            size="sm"
                            onClick={() => props.onSelectDocument(selectedNode().document_id!)}
                          >
                            Open document
                          </WorkspaceButton>
                          <Show when={props.onFocusGraphNode}>
                            <WorkspaceButton
                              tooltip="Expand one-hop relationships"
                              variant="ghost"
                              size="sm"
                              onClick={() =>
                                props.onFocusGraphNode!(selectedNode() as BrainGraphNode)
                              }
                            >
                              Expand one-hop relationships
                            </WorkspaceButton>
                          </Show>
                        </div>
                      </Show>
                    </div>
                  </DetailPanelBody>
                </Card>
              )}
            </Show>
          </div>
        </Match>
      </Switch>
    </>
  )
}
