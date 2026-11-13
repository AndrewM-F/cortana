import { afterEach, describe, expect, mock, test } from 'bun:test'
import type { BrainGraphPage } from '../types'
// Component suites register mock.module('./api'), which leaks across files in
// the shared runner. Load the real transport through a distinct specifier,
// then rebind './api' to it so the fetch doubles below actually apply.
const realApi = await import('./api?transport-test')
mock.module('./api', () => realApi)
const { getGraph, getReflection, getStatus } = realApi
const { listCanonicalMemories } = await import('./memoryApi')
const originalFetch = globalThis.fetch
afterEach(() => {
  globalThis.fetch = originalFetch
})
describe('status transport', () => {
  test('preserves the bounded warm-up message for a retryable status response', async () => {
    globalThis.fetch = mock(() =>
      Promise.resolve(
        new Response('Cortana is warming up; live status will be available shortly', {
          status: 503,
        })
      )
    ) as unknown as typeof fetch
    await expect(getStatus()).rejects.toThrow(
      'Cortana is warming up; live status will be available shortly'
    )
  })
  test('reports the warm-up message from the JSON error envelope', async () => {
    globalThis.fetch = mock(() =>
      Promise.resolve(
        Response.json(
          {
            code: 'unavailable',
            message: 'Cortana is warming up; live status will be available shortly',
            retryable: true,
          },
          { status: 503 }
        )
      )
    ) as unknown as typeof fetch
    await expect(getStatus()).rejects.toThrow(
      'Cortana is warming up; live status will be available shortly'
    )
  })
  test('keeps an unknown enveloped status failure generic', async () => {
    globalThis.fetch = mock(() =>
      Promise.resolve(
        Response.json({ code: 'internal', message: 'private database details' }, { status: 503 })
      )
    ) as unknown as typeof fetch
    await expect(getStatus()).rejects.toThrow('Status request failed (503)')
  })
  test('keeps unknown status failures generic', async () => {
    globalThis.fetch = mock(() =>
      Promise.resolve(
        new Response('private database details', {
          status: 503,
        })
      )
    ) as unknown as typeof fetch
    await expect(getStatus()).rejects.toThrow('Status request failed (503)')
  })
})
describe('graph transport', () => {
  const validGraph: BrainGraphPage = {
    nodes: [
      {
        id: 'document:one',
        kind: 'document',
        label: 'One',
        project: 'work',
        source: 'work-code',
        document_id: 'one',
      },
    ],
    edges: [],
    next_cursor: null,
  }
  test('accepts a bounded graph response', async () => {
    globalThis.fetch = mock(() =>
      Promise.resolve(Response.json(validGraph))
    ) as unknown as typeof fetch
    await expect(getGraph('work')).resolves.toEqual(validGraph)
  })
  test('sends the page cursor and every active graph filter over HTTP', async () => {
    const requestInputs: Array<RequestInfo | URL> = []
    globalThis.fetch = mock((input: RequestInfo | URL) => {
      requestInputs.push(input)
      const nextCursor =
        requestInputs.length === 1
          ? null
          : requestInputs.length === 2
            ? 'cursor-page-2'
            : 'cursor-page-3'
      return Promise.resolve(Response.json({ ...validGraph, next_cursor: nextCursor }))
    }) as unknown as typeof fetch

    await expect(
      getGraph('work', 'work-code', undefined, undefined, undefined, {
        focusDocumentId: 'release-doc',
        edgeKind: 'references',
        origin: 'inferred',
        minConfidence: 0.75,
      })
    ).resolves.toMatchObject({ next_cursor: null })
    await expect(
      getGraph('work', 'work-code', 'release notes', undefined, undefined, {
        edgeKind: 'references',
        origin: 'inferred',
        minConfidence: 0.75,
      })
    ).resolves.toMatchObject({ next_cursor: 'cursor-page-2' })
    await expect(
      getGraph('work', 'work-code', 'release notes', 'cursor-page-2', undefined, {
        edgeKind: 'references',
        origin: 'inferred',
        minConfidence: 0.75,
      })
    ).resolves.toMatchObject({ next_cursor: 'cursor-page-3' })

    const [focusedPageUrl, queryPageUrl, continuationUrl] = requestInputs.map(
      (input) => new URL(String(input), 'http://cortana.test')
    )
    expect(focusedPageUrl?.pathname).toBe('/v1/graph')
    expect(Object.fromEntries(focusedPageUrl!.searchParams)).toEqual({
      limit: '100',
      project: 'work',
      source: 'work-code',
      focus_document_id: 'release-doc',
      edge_kind: 'references',
      origin: 'inferred',
      min_confidence: '0.75',
    })
    expect(queryPageUrl?.pathname).toBe('/v1/graph')
    expect(Object.fromEntries(queryPageUrl!.searchParams)).toEqual({
      limit: '100',
      project: 'work',
      source: 'work-code',
      query: 'release notes',
      edge_kind: 'references',
      origin: 'inferred',
      min_confidence: '0.75',
    })
    expect(continuationUrl?.pathname).toBe('/v1/graph')
    expect(Object.fromEntries(continuationUrl!.searchParams)).toEqual({
      limit: '100',
      project: 'work',
      source: 'work-code',
      query: 'release notes',
      cursor: 'cursor-page-2',
      edge_kind: 'references',
      origin: 'inferred',
      min_confidence: '0.75',
    })
  })
  test('surfaces a stale-cursor conflict from the graph endpoint', async () => {
    let requestInput: RequestInfo | URL | undefined
    globalThis.fetch = mock((input: RequestInfo | URL) => {
      requestInput = input
      return Promise.resolve(new Response('stale graph cursor', { status: 409 }))
    }) as unknown as typeof fetch

    await expect(getGraph('work', undefined, undefined, 'expired-cursor')).rejects.toThrow(
      'Graph data failed (409)'
    )
    const url = new URL(String(requestInput), 'http://cortana.test')
    expect(url.searchParams.get('cursor')).toBe('expired-cursor')
  })
  test('rejects malformed, dangling, or unsafe graph records before rendering', async () => {
    globalThis.fetch = mock(() =>
      Promise.resolve(
        Response.json({
          ...validGraph,
          edges: [
            {
              source: 'document:one',
              target: 'document:missing',
              kind: 'references',
            },
          ],
        })
      )
    ) as unknown as typeof fetch
    await expect(getGraph('work')).rejects.toThrow('Graph response was malformed')
    globalThis.fetch = mock(() =>
      Promise.resolve(
        Response.json({
          ...validGraph,
          edges: [
            {
              source: 'document:one',
              target: 'document:one',
              kind: 'references',
              origin: 'inferred',
              confidence: 2,
              support: 'not provenance',
            },
          ],
        })
      )
    ) as unknown as typeof fetch
    await expect(getGraph('work')).rejects.toThrow('Graph response was malformed')
  })
})
describe('reflection transport', () => {
  test('posts a bounded scoped request to the reflection endpoint', async () => {
    let requestInput: RequestInfo | URL | undefined
    let requestInit: RequestInit | undefined
    globalThis.fetch = mock((input: RequestInfo | URL, init?: RequestInit) => {
      requestInput = input
      requestInit = init
      return Promise.resolve(
        Response.json({
          contract_version: 'memory-reflection.v1',
          request_digest: 'request-digest',
          status: 'completed',
          objective: 'Review launch risk',
          project: 'work',
          memory_revision: 4,
          privacy_scope_digest: 'scope-digest',
          provider: {
            policy: 'deterministic-only',
            selected: 'deterministic',
            status: 'succeeded',
          },
          claims: [],
          patterns: [],
          tensions: [],
          recommendations: [],
          chronology: [],
          proposed_candidates: [],
          evidence_ids: [],
          metrics: {
            memories_considered: 0,
            memories_included: 0,
            evidence_considered: 0,
            evidence_included: 0,
            estimated_tokens: 0,
            canonical_memory_mutated: false,
          },
        })
      )
    }) as unknown as typeof fetch
    await getReflection('Review launch risk', 'work', 'github')
    expect(String(requestInput)).toBe('/v1/memory/reflect')
    expect(requestInit?.method).toBe('POST')
    expect(JSON.parse(String(requestInit?.body))).toEqual({
      objective: 'Review launch risk',
      project: 'work',
      memory: {
        limit: 32,
      },
      include_evidence: true,
      token_budget: 2048,
      provider_policy: 'deterministic-only',
      deadline_ms: 5000,
      source: 'github',
    })
  })
})
describe('canonical memory transport', () => {
  const memory = {
    id: 'memory-1',
    kind: 'preference',
    project: 'work',
    title: 'Release preference',
    content: 'Prefer concise release notes.',
    confidence: 0.9,
    importance: 0.8,
    updated_at: '2026-08-25T00:00:00Z',
  }
  test('reads the export truncation header into the page', async () => {
    globalThis.fetch = mock(() =>
      Promise.resolve(Response.json([memory], { headers: { 'x-cortana-truncated': 'true' } }))
    ) as unknown as typeof fetch
    await expect(listCanonicalMemories('work')).resolves.toEqual({
      memories: [memory],
      truncated: true,
    })
    globalThis.fetch = mock(() =>
      Promise.resolve(Response.json([memory]))
    ) as unknown as typeof fetch
    await expect(listCanonicalMemories('work')).resolves.toEqual({
      memories: [memory],
      truncated: false,
    })
  })
})
