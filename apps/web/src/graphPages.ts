import type { BrainGraphPage } from './types'

// Mirrors RelationshipSupport's per-list bounds in crates/core/src/knowledge_graph.rs.
const MAX_GRAPH_SUPPORT_ITEMS = 64

function graphEdgeIdentity(edge: BrainGraphPage['edges'][number]): string {
  return JSON.stringify([edge.source, edge.target, edge.kind, edge.origin ?? null])
}

function mergeSupportList(first: readonly string[], next: readonly string[]): string[] {
  const merged: string[] = []
  const seen = new Set<string>()
  for (const value of [...first, ...next]) {
    if (!seen.has(value) && merged.length < MAX_GRAPH_SUPPORT_ITEMS) {
      seen.add(value)
      merged.push(value)
    }
  }
  return merged
}

function mergeGraphEdgeSupport(
  first: BrainGraphPage['edges'][number],
  next: BrainGraphPage['edges'][number]
): BrainGraphPage['edges'][number] {
  if (!first.support && !next.support) return first

  const firstSupport = first.support ?? { record_ids: [], invalidation_keys: [] }
  const nextSupport = next.support ?? { record_ids: [], invalidation_keys: [] }
  return {
    ...first,
    support: {
      record_ids: mergeSupportList(firstSupport.record_ids, nextSupport.record_ids),
      invalidation_keys: mergeSupportList(
        firstSupport.invalidation_keys,
        nextSupport.invalidation_keys
      ),
    },
  }
}

type GraphPageIndex = { nodeIds: Set<string>; edgeIndexes: Map<string, number> }

// The identity index of each merged page, so appending the next page only
// walks that page instead of re-keying every node and edge loaded so far.
const pageIndexes = new WeakMap<BrainGraphPage, GraphPageIndex>()

function mergedPageIndex(page: BrainGraphPage): GraphPageIndex {
  const known = pageIndexes.get(page)
  if (known) return known
  const edgeIndexes = new Map<string, number>()
  page.edges.forEach((edge, index) => edgeIndexes.set(graphEdgeIdentity(edge), index))
  return { nodeIds: new Set(page.nodes.map((node) => node.id)), edgeIndexes }
}

/**
 * Append one page to an already merged graph page. The result takes over the
 * merged page's index; appending to the same merged page again rebuilds it.
 */
export function appendGraphPage(merged: BrainGraphPage, page: BrainGraphPage): BrainGraphPage {
  return mergePage(merged, page, true)
}

function mergePage(merged: BrainGraphPage, page: BrainGraphPage, copy: boolean): BrainGraphPage {
  const index = mergedPageIndex(merged)
  pageIndexes.delete(merged)
  const nodes = copy ? merged.nodes.slice() : merged.nodes
  const edges = copy ? merged.edges.slice() : merged.edges
  for (const node of page.nodes) {
    if (!index.nodeIds.has(node.id)) {
      index.nodeIds.add(node.id)
      nodes.push(node)
    }
  }
  for (const edge of page.edges) {
    const edgeId = graphEdgeIdentity(edge)
    const existingIndex = index.edgeIndexes.get(edgeId)
    if (existingIndex === undefined) {
      index.edgeIndexes.set(edgeId, edges.length)
      edges.push(edge)
    } else {
      edges[existingIndex] = mergeGraphEdgeSupport(edges[existingIndex]!, edge)
    }
  }
  const result = { ...merged, nodes, edges, next_cursor: page.next_cursor ?? null }
  pageIndexes.set(result, index)
  return result
}

export function mergeGraphPages(pages: readonly BrainGraphPage[]): BrainGraphPage {
  const first = pages[0]
  if (!first) return { nodes: [], edges: [], next_cursor: null }
  // Start from an empty page so duplicates inside the first page merge too.
  // Intermediate snapshots never escape a refresh, so they can share their arrays.
  return pages.reduce<BrainGraphPage>((merged, page) => mergePage(merged, page, false), {
    ...first,
    nodes: [],
    edges: [],
  })
}
