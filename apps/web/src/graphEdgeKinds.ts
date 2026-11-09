import type { BrainGraphPage } from './types'

export type GraphEdgeKind = BrainGraphPage['edges'][number]['kind']
export type GraphEdgeOrigin = NonNullable<BrainGraphPage['edges'][number]['origin']>

/** Runtime contract for graph edge kinds accepted from the API. */
const GRAPH_EDGE_KINDS = [
  'contains',
  'references',
  'backlink',
  'nearby',
  'same-thread',
  'authored-by',
  'mentions',
  'temporal',
  'semantically-related',
  'supports',
  'contradicts',
  'reinforces',
  'supersedes',
  'observes',
  'derives',
  'depends-on',
  'defines',
  'calls',
  'imports',
] as const satisfies readonly GraphEdgeKind[]

/** Matches the server's default enabled relationship set for older responses. */
const DEFAULT_GRAPH_EDGE_KINDS = [
  'contains',
  'references',
  'backlink',
  'nearby',
  'same-thread',
  'authored-by',
  'mentions',
  'temporal',
  'supports',
  'contradicts',
  'derives',
] as const satisfies readonly GraphEdgeKind[]

const GRAPH_EDGE_ORIGINS = [
  'explicit',
  'derived',
  'inferred',
] as const satisfies readonly GraphEdgeOrigin[]

const graphEdgeKindSet = new Set<string>(GRAPH_EDGE_KINDS)
const graphEdgeOriginSet = new Set<string>(GRAPH_EDGE_ORIGINS)

export function isGraphEdgeKind(value: string): value is GraphEdgeKind {
  return graphEdgeKindSet.has(value)
}

export function isGraphEdgeOrigin(value: string): value is GraphEdgeOrigin {
  return graphEdgeOriginSet.has(value)
}

export function isGraphEdgeKindList(value: unknown): value is GraphEdgeKind[] {
  if (!Array.isArray(value) || value.length > GRAPH_EDGE_KINDS.length) return false
  const seen = new Set<string>()
  for (const candidate of value) {
    if (typeof candidate !== 'string' || !isGraphEdgeKind(candidate) || seen.has(candidate)) {
      return false
    }
    seen.add(candidate)
  }
  return true
}

/** Invalid or absent metadata falls back to the pre-metadata default filter set. */
export function graphEdgeKindOptions(value: unknown): readonly GraphEdgeKind[] {
  return isGraphEdgeKindList(value) ? value : DEFAULT_GRAPH_EDGE_KINDS
}
