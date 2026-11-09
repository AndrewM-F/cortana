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

export function mergeGraphPages(pages: readonly BrainGraphPage[]): BrainGraphPage {
  const first = pages[0]
  if (!first) return { nodes: [], edges: [], next_cursor: null }

  const nodes: BrainGraphPage['nodes'] = []
  const nodeIds = new Set<string>()
  const edges: BrainGraphPage['edges'] = []
  const edgeIndexes = new Map<string, number>()
  for (const page of pages) {
    for (const node of page.nodes) {
      if (!nodeIds.has(node.id)) {
        nodeIds.add(node.id)
        nodes.push(node)
      }
    }
    for (const edge of page.edges) {
      const edgeId = graphEdgeIdentity(edge)
      const existingIndex = edgeIndexes.get(edgeId)
      if (existingIndex === undefined) {
        edgeIndexes.set(edgeId, edges.length)
        edges.push(edge)
      } else {
        edges[existingIndex] = mergeGraphEdgeSupport(edges[existingIndex]!, edge)
      }
    }
  }

  return {
    ...first,
    nodes,
    edges,
    next_cursor: pages.at(-1)?.next_cursor ?? null,
  }
}
