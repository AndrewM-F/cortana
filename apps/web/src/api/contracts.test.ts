import { describe, expect, it } from 'bun:test'
import {
  CONTEXT_CONTRACT_VERSION,
  isContextBundleV1,
  RETRIEVAL_CONTRACT_VERSION,
} from './contracts'
import { parseContextBundle } from './responseParsers'
describe('public contract fixtures', () => {
  it('accepts the required v1 ContextBundle envelope', () => {
    expect(
      isContextBundleV1({
        contract_version: CONTEXT_CONTRACT_VERSION,
        context_bundle_id: `ctx_${'a'.repeat(64)}`,
        canonical_digest: 'a'.repeat(64),
        created_at: '2026-01-01T00:00:00.000Z',
        token_budget: 8000,
        query: 'release process',
        context: '# Cortana evidence context',
        evidence: [],
        memories: [],
        metrics: {
          retrieved: 0,
          included: 0,
          omitted: 0,
          estimated_tokens: 1,
          max_tokens: 8000,
        },
        retrieval_mode: 'hybrid',
        degradation: null,
        retrieval_warning: null,
        corpus_revision: 3,
        memory_revision: 2,
        embedding_fingerprint: 'deterministic:16',
        retrieval_contract_version: RETRIEVAL_CONTRACT_VERSION,
        privacy_scope_digest: 'b'.repeat(64),
      })
    ).toBe(true)
  })
  it('rejects a bundle that omits its pinning metadata', () => {
    expect(
      isContextBundleV1({
        query: 'release process',
        context: '',
        evidence: [],
        metrics: {
          retrieved: 0,
          included: 0,
          omitted: 0,
          estimated_tokens: 1,
          max_tokens: 256,
        },
      })
    ).toBe(false)
  })
})

describe('ContextBundle response decoder', () => {
  const unversioned = {
    query: 'release process',
    context: '# Cortana evidence context',
    evidence: [],
    metrics: { retrieved: 0, included: 0, omitted: 0, estimated_tokens: 1, max_tokens: 256 },
  }
  const current = {
    ...unversioned,
    contract_version: 'cortana.context.v1',
    retrieval_contract_version: 'cortana.retrieval.v2',
    context_bundle_id: `ctx_${'a'.repeat(64)}`,
    canonical_digest: 'a'.repeat(64),
    privacy_scope_digest: 'b'.repeat(64),
    created_at: '2026-01-01T00:00:00.000Z',
    token_budget: 256,
    corpus_revision: 3,
    memory_revision: null,
  }

  it('accepts historical unversioned and v1 payloads and current v2 retrieval pins', () => {
    const legacy = { ...current, retrieval_contract_version: 'cortana.retrieval.v1' }
    for (const value of [unversioned, legacy, current])
      expect(parseContextBundle(value)).toBe(value)
  })

  it.each([
    { contract_version: 'cortana.context.v2' },
    { retrieval_contract_version: 'cortana.retrieval.v3' },
    { retrieval_contract_version: undefined },
    { canonical_digest: 'c'.repeat(64) },
    { privacy_scope_digest: 'z'.repeat(64) },
    { token_budget: -1 },
    { corpus_revision: Number.MAX_SAFE_INTEGER + 1 },
    { memory_revision: 1.5 },
  ])('rejects malformed or unsupported versioned pins %#', (change) => {
    expect(() => parseContextBundle({ ...current, ...change })).toThrow('Context bundle')
  })
})
