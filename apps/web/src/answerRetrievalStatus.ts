import type { AnswerResponse } from './types'

// The runtime's wording after this prefix names its fallback and has changed between versions.
const RERANKER_WARNING = 'local model reranking unavailable;'

const isRerankerWarning = (warning: string) => warning.startsWith(RERANKER_WARNING)

export function answerRetrievalStatus(response: AnswerResponse | null | undefined) {
  const mode = response?.retrieval_mode
  const warnings = response?.warnings ?? []
  const rerankerUnavailable =
    mode === 'rerank-fallback' ||
    response?.degradation?.code === 'reranker_unavailable' ||
    warnings.some(isRerankerWarning)
  const incomplete = mode === 'incomplete'
  const lexical =
    mode === 'lexical-fallback' ||
    (Boolean(response?.retrieval_degraded) && !incomplete && !rerankerUnavailable)
  const statuses: string[] = []
  if (incomplete) statuses.push('Retrieval incomplete. Evidence may be partial.')
  else if (lexical) statuses.push('Semantic search unavailable. Showing exact-term matches.')
  if (rerankerUnavailable) {
    statuses.push(
      incomplete || lexical
        ? 'Model reranking unavailable. Showing retrieved results.'
        : 'Model reranking unavailable. Showing hybrid search results.'
    )
  }
  return {
    label: incomplete
      ? 'incomplete retrieval'
      : lexical
        ? 'lexical fallback'
        : rerankerUnavailable
          ? 'rerank fallback'
          : mode || 'hybrid retrieval',
    warnings: warnings.filter((warning) => !isRerankerWarning(warning)),
    statuses,
  }
}
