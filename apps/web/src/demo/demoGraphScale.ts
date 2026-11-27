import type { BrainGraphPage } from '../types'

/**
 * Synthetic paged graph for the 10k-node map performance check
 * (`?demo=graph-scale`). It is provider-free fixture data: one workspace,
 * a few sources, and documents that each belong to a source and reference an
 * earlier document, served in cursor pages like `/v1/graph`.
 */
export const GRAPH_SCALE_NODE_COUNT = 10_000
export const GRAPH_SCALE_PAGE_SIZE = 500

const CONTRACT_VERSION = 'cortana.knowledge-graph.v1' as const
const DERIVATION_VERSION = 'cortana.graph-derivation.v1'
const PROJECT = 'demo'
const UPDATED_AT = '2026-01-01T00:00:00.000Z'
const SOURCES = Object.freeze(['work-drive', 'work-code', 'team-slack', 'personal-notes'])
const WORKSPACE_ID = `workspace:${PROJECT}`
// The workspace and its sources lead the first page.
const HUB_COUNT = 1 + SOURCES.length
const DOCUMENT_COUNT = GRAPH_SCALE_NODE_COUNT - HUB_COUNT

type Node = BrainGraphPage['nodes'][number]
type Edge = BrainGraphPage['edges'][number]

const sourceId = (source: string) => `source:${PROJECT}:${source}`
const documentId = (index: number) => `document:graph-scale-${index}`

function node(id: string, kind: Node['kind'], label: string, source: string | null): Node {
  const documentRecord = kind === 'document' ? id.slice('document:'.length) : null
  return {
    contract_version: CONTRACT_VERSION,
    id,
    kind,
    label,
    project: PROJECT,
    source,
    canonical_record_id: documentRecord ?? label,
    document_id: documentRecord,
    updated_at: UPDATED_AT,
    acl: [],
    content_revision: UPDATED_AT,
    lifecycle_status: 'active',
  }
}

function edge(source: string, target: string, kind: Edge['kind'], record: string): Edge {
  return {
    contract_version: CONTRACT_VERSION,
    source,
    target,
    kind,
    origin: kind === 'contains' ? 'explicit' : 'derived',
    derivation_version: DERIVATION_VERSION,
    confidence: kind === 'contains' ? null : 0.8,
    citation_authority: kind === 'contains',
    updated_at: UPDATED_AT,
    project: PROJECT,
    acl: [],
    support: {
      record_ids: [record],
      invalidation_keys: [`document:${record}@updated:${UPDATED_AT}`],
    },
  }
}

function cursorOffset(cursor: string | undefined): number {
  if (!cursor) return 0
  const match = /^graph-scale:(\d+)$/.exec(cursor)
  const offset = match ? Number(match[1]) : Number.NaN
  if (!Number.isSafeInteger(offset) || offset <= 0 || offset >= DOCUMENT_COUNT) {
    throw new Error('graph scale cursor was malformed')
  }
  return offset
}

/** One page of the synthetic 10k-node graph, starting at `cursor`. */
export function graphScalePage(cursor?: string): BrainGraphPage {
  const offset = cursorOffset(cursor)
  const nodes: Node[] = []
  const edges: Edge[] = []
  if (offset === 0) {
    nodes.push(node(WORKSPACE_ID, 'workspace', PROJECT, null))
    for (const source of SOURCES) {
      nodes.push(node(sourceId(source), 'source', source, source))
      edges.push(edge(WORKSPACE_ID, sourceId(source), 'contains', source))
    }
  }
  const documentBudget = GRAPH_SCALE_PAGE_SIZE - nodes.length
  const end = Math.min(DOCUMENT_COUNT, offset + documentBudget)
  for (let index = offset; index < end; index += 1) {
    const source = SOURCES[index % SOURCES.length]!
    const id = documentId(index)
    const record = `graph-scale-${index}`
    nodes.push(
      node(id, 'document', `Graph scale document ${String(index + 1).padStart(5, '0')}`, source)
    )
    edges.push(edge(sourceId(source), id, 'contains', record))
    // A deterministic reference to an earlier document gives the layout
    // cross-links between clusters, the way real corpora have them.
    if (index > 0) edges.push(edge(id, documentId((index * 7919) % index), 'references', record))
  }
  return {
    contract_version: CONTRACT_VERSION,
    nodes,
    edges,
    next_cursor: end < DOCUMENT_COUNT ? `graph-scale:${end}` : null,
  }
}
