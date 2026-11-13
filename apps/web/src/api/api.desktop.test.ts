import { afterEach, expect, mock, test } from 'bun:test'
import type { ServiceResult } from '@adea-ai/app-framework/service-registry'
import type { BrainGraphPage } from '../types'

const graphPage: BrainGraphPage = {
  nodes: [
    {
      id: 'document:release-process',
      kind: 'document',
      label: 'Release process',
      project: 'work',
      source: 'work-code',
      document_id: 'release-process-id',
    },
  ],
  edges: [],
  next_cursor: 'cursor-page-2',
}
const calls: Array<[string, unknown]> = []
let cursorConflict = false
let reply: ServiceResult | undefined
const invokeService = mock(async (name: string, input: unknown): Promise<ServiceResult> => {
  calls.push([name, input])
  if (reply) return reply
  if (cursorConflict) {
    return {
      ok: false,
      code: 'service_error',
      error: {
        code: 'runtime_error',
        message: 'Cortana runtime request failed with status 409',
      },
    }
  }
  return {
    ok: true,
    value: {
      ...graphPage,
      next_cursor:
        calls.length === 1 ? null : calls.length === 2 ? 'cursor-page-2' : 'cursor-page-3',
    },
  }
})
const createDesktopClient = mock(() => ({ invoke: invokeService }))
mock.module('@adea-ai/app-framework/desktop-client', () => ({ createDesktopClient }))

const bootstrapKey = '__frameworkAcquireBootstrap'
const hadBootstrap = Reflect.has(globalThis, bootstrapKey)
const previousBootstrap = Reflect.get(globalThis, bootstrapKey)
Reflect.set(globalThis, bootstrapKey, () => {})
const { getGraph, isDesktopApp, openDesktopUrl } = await import('./api')
const { listCanonicalMemories } = await import('./memoryApi')

afterEach(() => {
  calls.length = 0
  cursorConflict = false
  reply = undefined
  if (hadBootstrap) Reflect.set(globalThis, bootstrapKey, previousBootstrap)
  else Reflect.deleteProperty(globalThis, bootstrapKey)
})

test('dispatches focused graph and paginated graph requests through Desktop services', async () => {
  expect(isDesktopApp).toBe(true)

  await expect(
    getGraph('work', 'work-code', undefined, undefined, undefined, {
      focusDocumentId: 'release-process-id',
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

  expect(calls).toEqual([
    [
      'brain_graph',
      {
        request: {
          project: 'work',
          source: 'work-code',
          query: null,
          cursor: null,
          focus_document_id: 'release-process-id',
          edge_kind: 'references',
          origin: 'inferred',
          min_confidence: 0.75,
          limit: 100,
        },
      },
    ],
    [
      'brain_graph',
      {
        request: {
          project: 'work',
          source: 'work-code',
          query: 'release notes',
          cursor: null,
          focus_document_id: null,
          edge_kind: 'references',
          origin: 'inferred',
          min_confidence: 0.75,
          limit: 100,
        },
      },
    ],
    [
      'brain_graph',
      {
        request: {
          project: 'work',
          source: 'work-code',
          query: 'release notes',
          cursor: 'cursor-page-2',
          focus_document_id: null,
          edge_kind: 'references',
          origin: 'inferred',
          min_confidence: 0.75,
          limit: 100,
        },
      },
    ],
  ])
  expect(createDesktopClient).toHaveBeenCalledTimes(1)

  cursorConflict = true
  await expect(
    getGraph('work', 'work-code', 'release notes', 'cursor-page-2', undefined, {
      edgeKind: 'references',
      origin: 'inferred',
      minConfidence: 0.75,
    })
  ).rejects.toThrow('Cortana runtime request failed with status 409')
  expect(calls.at(-1)?.[0]).toBe('brain_graph')
  expect(calls.at(-1)?.[1]).toEqual({
    request: {
      project: 'work',
      source: 'work-code',
      query: 'release notes',
      cursor: 'cursor-page-2',
      focus_document_id: null,
      edge_kind: 'references',
      origin: 'inferred',
      min_confidence: 0.75,
      limit: 100,
    },
  })
})

test('web links open through the framework browser service and other schemes through the bridge', async () => {
  reply = { ok: true, value: { opened: true } }
  await openDesktopUrl('https://example.com/doc')
  reply = { ok: true, value: null }
  await openDesktopUrl('mailto:owner@example.com')
  expect(calls).toEqual([
    ['shell.open-external', { url: 'https://example.com/doc' }],
    ['desktop_url_open', { url: 'mailto:owner@example.com' }],
  ])
  reply = { ok: true, value: { opened: false } }
  await expect(openDesktopUrl('https://example.com/doc')).rejects.toThrow(
    'The system browser did not open the link'
  )
})

test('canonical memories carry the bridge truncation flag and accept an older bare array', async () => {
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
  reply = { ok: true, value: { memories: [memory], truncated: true } }
  expect(await listCanonicalMemories('work')).toEqual({ memories: [memory], truncated: true })
  expect(calls.at(-1)).toEqual([
    'brain_memory_export',
    { request: { project: 'work', limit: 100 } },
  ])
  reply = { ok: true, value: [memory] }
  expect(await listCanonicalMemories()).toEqual({ memories: [memory], truncated: false })
})
