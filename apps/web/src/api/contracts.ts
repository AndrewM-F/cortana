export const CONTEXT_CONTRACT_VERSION = 'cortana.context.v1'
export const RETRIEVAL_CONTRACT_VERSION = 'cortana.retrieval.v2'
const LEGACY_RETRIEVAL_CONTRACT_VERSION = 'cortana.retrieval.v1'
/** Mirrors `DERIVED_MEMORY_CONTRACT_VERSION` in `crates/core/src/derived.rs`. */
export const DERIVED_MEMORY_CONTRACT_VERSION = 'cortana.memory-derived.v1'

export function isNonnegativeSafeInteger(value: unknown): value is number {
  return typeof value === 'number' && value >= 0 && Number.isSafeInteger(value)
}

/** Validate the v1 context envelope with current or legacy retrieval metadata. */
export function isContextBundleV1(value: Record<string, unknown>): boolean {
  return (
    value['contract_version'] === CONTEXT_CONTRACT_VERSION &&
    (value['retrieval_contract_version'] === RETRIEVAL_CONTRACT_VERSION ||
      value['retrieval_contract_version'] === LEGACY_RETRIEVAL_CONTRACT_VERSION) &&
    typeof value['canonical_digest'] === 'string' &&
    /^[a-f0-9]{64}$/.test(value['canonical_digest']) &&
    value['context_bundle_id'] === `ctx_${value['canonical_digest']}` &&
    typeof value['privacy_scope_digest'] === 'string' &&
    /^[a-f0-9]{64}$/.test(value['privacy_scope_digest']) &&
    typeof value['created_at'] === 'string' &&
    Number.isFinite(Date.parse(value['created_at'])) &&
    isNonnegativeSafeInteger(value['token_budget']) &&
    isNonnegativeSafeInteger(value['corpus_revision']) &&
    (value['memory_revision'] == null || isNonnegativeSafeInteger(value['memory_revision']))
  )
}
