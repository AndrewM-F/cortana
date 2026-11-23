//! The native memory review API. Only the memory review in Settings uses it,
//! so it loads with that view instead of the startup chunk.

import { authorizedFetch, invokeDesktop, isDemoMode, isDesktopApp } from './api'
import {
  assertArray,
  assertRecord,
  requireBoolean,
  requireNumber,
  requireString,
} from './responseValidation'
import type {
  AgentMemory,
  CandidatePage,
  CanonicalMemoryPage,
  DerivedMemoryResponse,
  MemoryCandidate,
  MemoryCandidateActionResult,
  MemoryCandidateClassification,
  MemoryReviewPolicy,
} from '../types'

const demoForgotten = new Set<string>()

export async function listMemoryCandidates(
  project?: string,
  queryValue?: string,
  status?: string
): Promise<MemoryCandidate[]> {
  if (isDemoMode) {
    const needle = queryValue?.trim().toLowerCase()
    const { demoMemoryCandidates } = await import('../demo/demo')
    return demoMemoryCandidates.filter(
      (candidate) =>
        (!project || candidate.project === project) &&
        (!status || candidate.status === status) &&
        (!needle ||
          `${candidate.title} ${candidate.content} ${candidate.project} ${candidate.source}`
            .toLowerCase()
            .includes(needle))
    )
  }
  const request = {
    project: project || null,
    limit: 1000,
    query: queryValue || null,
    status: status || null,
  }
  if (isDesktopApp) {
    const page = await invokeDesktop<CandidatePage>('brain_memory_candidates', { request })
    if (page.truncated) {
      throw new Error('List truncated. Narrow the search or filter.')
    }
    return page.candidates
  }
  const query = new URLSearchParams({ limit: '1000' })
  if (project) query.set('project', project)
  if (queryValue) query.set('query', queryValue)
  if (status) query.set('status', status)
  const response = await authorizedFetch(`/v1/memory/candidates?${query}`, {})
  if (!response.ok) throw new Error(`Memory candidate review failed (${response.status})`)
  const page = parseCandidatePage(await response.json())
  if (page.truncated) {
    throw new Error('List truncated. Narrow the search or filter.')
  }
  return page.candidates
}

export async function classifyMemoryCandidate(id: string): Promise<MemoryCandidateClassification> {
  if (isDemoMode) {
    const { demoMemoryClassification } = await import('../demo/demo')
    return { ...demoMemoryClassification, candidate_id: id }
  }
  if (isDesktopApp) {
    return parseMemoryCandidateClassification(
      await invokeDesktop<unknown>('brain_memory_candidate_action', {
        id,
        action: 'classify',
        request: null,
      })
    )
  }
  const response = await authorizedFetch(
    `/v1/memory/candidates/${encodeURIComponent(id)}/classify`,
    { method: 'POST' }
  )
  if (!response.ok) throw new Error(`Memory candidate classification failed (${response.status})`)
  return parseMemoryCandidateClassification(await response.json())
}

export type MemoryCandidateAction =
  | 'approve'
  | 'edit-approve'
  | 'working'
  | 'supersede'
  | 'reject'
  | 'redact'
  | 'retry'

export async function actOnMemoryCandidate(
  id: string,
  action: MemoryCandidateAction,
  policy: MemoryReviewPolicy,
  edit?: { title: string; content: string }
): Promise<MemoryCandidateActionResult> {
  if (isDemoMode) {
    return {
      status: action === 'reject' || action === 'redact' ? action : 'review',
      updated: false,
      memory_id: null,
    }
  }
  const request = { policy: consolidationPolicy(policy), edit: edit || null }
  if (isDesktopApp) {
    return parseMemoryCandidateActionResult(
      await invokeDesktop<unknown>('brain_memory_candidate_action', {
        id,
        action,
        request,
      })
    )
  }
  if (action === 'edit-approve') {
    const edited = await authorizedFetch(`/v1/memory/candidates/${encodeURIComponent(id)}/edit`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(edit),
    })
    if (!edited.ok) throw new Error(`Memory candidate edit failed (${edited.status})`)
  }
  if (action === 'working') {
    const working = await authorizedFetch(
      `/v1/memory/candidates/${encodeURIComponent(id)}/working`,
      {
        method: 'POST',
      }
    )
    if (!working.ok) throw new Error(`Memory candidate working failed (${working.status})`)
  }
  if (action === 'retry') {
    const retry = await authorizedFetch(`/v1/memory/candidates/${encodeURIComponent(id)}/retry`, {
      method: 'POST',
    })
    if (!retry.ok) throw new Error(`Memory candidate retry failed (${retry.status})`)
  }
  const suffix = action === 'reject' ? 'cancel' : action === 'redact' ? 'redact' : 'consolidate'
  const response = await authorizedFetch(
    `/v1/memory/candidates/${encodeURIComponent(id)}/${suffix}`,
    suffix === 'consolidate'
      ? {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            policy: request.policy,
            explicit_approval: true,
            action: action === 'supersede' ? 'supersede' : null,
          }),
        }
      : { method: 'POST' }
  )
  if (!response.ok) throw new Error(`Memory candidate ${action} failed (${response.status})`)
  return parseMemoryCandidateActionResult(await response.json())
}

export async function setMemoryConsolidationPaused(paused: boolean): Promise<void> {
  if (isDemoMode) return
  if (isDesktopApp) {
    await invokeDesktop('brain_memory_consolidation_control', {
      action: paused ? 'pause' : 'resume',
    })
    return
  }
  const response = await authorizedFetch(
    `/v1/memory/consolidation/${paused ? 'pause' : 'resume'}`,
    { method: 'POST' }
  )
  if (!response.ok) throw new Error(`Memory consolidation control failed (${response.status})`)
}

export async function getMemoryConsolidationState(): Promise<{
  paused: boolean
  canControl: boolean
}> {
  if (isDemoMode) return { paused: false, canControl: true }
  if (isDesktopApp) {
    return parseConsolidationState(
      await invokeDesktop<{ paused: boolean; can_control: boolean }>(
        'brain_memory_consolidation_control',
        {
          action: 'status',
        }
      )
    )
  }
  const response = await authorizedFetch('/v1/memory/consolidation/status', {})
  if (!response.ok) throw new Error(`Memory consolidation status failed (${response.status})`)
  return parseConsolidationState(await response.json())
}

export async function listDerivedMemories(project?: string): Promise<DerivedMemoryResponse> {
  if (isDemoMode) return (await import('../demo/demo')).demoDerivedMemories
  const request = { project: project || null, limit: 64 }
  if (isDesktopApp) {
    return parseDerivedMemoryResponse(
      await invokeDesktop<unknown>('brain_memory_derived', { request })
    )
  }
  const query = new URLSearchParams({ limit: '64' })
  if (project) query.set('project', project)
  const response = await authorizedFetch(`/v1/memory/derived?${query}`, {})
  if (!response.ok) throw new Error(`Derived memory review failed (${response.status})`)
  return parseDerivedMemoryResponse(await response.json())
}

export async function listCanonicalMemories(project?: string): Promise<CanonicalMemoryPage> {
  if (isDemoMode) {
    const { demoCanonicalMemories } = await import('../demo/demo')
    return {
      memories: demoCanonicalMemories.filter(
        (memory) => !demoForgotten.has(memory.id) && (!project || memory.project === project)
      ),
      truncated: false,
    }
  }
  const request = { project: project || null, limit: 100 }
  if (isDesktopApp) {
    return parseCanonicalMemoryPage(
      await invokeDesktop<unknown>('brain_memory_export', { request })
    )
  }
  const query = new URLSearchParams({ limit: '100' })
  if (project) query.set('project', project)
  const response = await authorizedFetch(`/v1/memory/export?${query}`, {})
  if (!response.ok) throw new Error(`Canonical memory review failed (${response.status})`)
  // The export body stays a bare array; a response-budget cut is reported
  // only in this header.
  return {
    memories: parseAgentMemories(await response.json()),
    truncated: response.headers.get('x-cortana-truncated') === 'true',
  }
}

export async function forgetCanonicalMemory(id: string): Promise<void> {
  if (isDemoMode) {
    demoForgotten.add(id)
    return
  }
  const result = isDesktopApp
    ? await invokeDesktop<unknown>('brain_memory_forget', { id })
    : await authorizedFetch('/v1/memory/forget', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ id }),
      }).then((response) => {
        if (!response.ok) throw new Error(`Forget failed (${response.status})`)
        return response.json() as Promise<unknown>
      })
  const record = assertRecord(result, 'Forget memory')
  if (record['id'] !== id || record['forgotten'] !== true)
    throw new Error('Forget was not recorded.')
}

function consolidationPolicy(policy: MemoryReviewPolicy) {
  return {
    version: 'cortana.memory.consolidation.v1',
    enabled: true,
    auto_retain_min_confidence: 0.9,
    auto_retain_min_importance: 0.65,
    max_queue: 1000,
    max_retries: 3,
    retry_backoff_seconds:
      policy.schedule === 'daily' ? 86_400 : policy.schedule === 'hourly' ? 3_600 : 0,
    candidate_expiry_days: policy.candidateExpiryDays,
    preferences: {
      allow_auto_retain: policy.autoCommit,
      allow_working_retention: true,
    },
    ceilings: {
      max_working_days: policy.maxWorkingDays,
      max_durable_days: policy.maxDurableDays,
      max_active: policy.maxActive,
    },
  }
}

function parseCandidatePage(value: unknown): CandidatePage {
  const record = assertRecord(value, 'Memory candidates')
  const candidates = assertArray(record['candidates'], 'Memory candidates', 'candidates')
  for (const candidate of candidates) assertRecord(candidate, 'Memory candidates entry')
  requireBoolean(record, 'truncated', 'Memory candidates')
  return value as CandidatePage
}

function parseMemoryCandidateClassification(value: unknown): MemoryCandidateClassification {
  const record = assertRecord(value, 'Candidate classification')
  requireString(record, 'candidate_id', 'Candidate classification')
  requireString(record, 'classification', 'Candidate classification')
  requireNumber(record, 'confidence', 'Candidate classification')
  assertArray(record['supporting_memory_ids'], 'Candidate classification', 'supporting_memory_ids')
  requireString(record, 'explanation', 'Candidate classification')
  return value as MemoryCandidateClassification
}

function parseMemoryCandidateActionResult(value: unknown): MemoryCandidateActionResult {
  const record = assertRecord(value, 'Candidate action')
  requireString(record, 'status', 'Candidate action')
  const decision = record['decision']
  if (decision !== null && decision !== undefined) {
    const decisionRecord = assertRecord(decision, 'Candidate action decision')
    requireString(decisionRecord, 'decision', 'Candidate action')
    requireString(decisionRecord, 'classification', 'Candidate action')
  }
  return value as MemoryCandidateActionResult
}

function parseDerivedMemoryResponse(value: unknown): DerivedMemoryResponse {
  const record = assertRecord(value, 'Derived memory')
  requireString(record, 'contract_version', 'Derived memory')
  requireNumber(record, 'memory_revision', 'Derived memory')
  const representations = assertArray(
    record['representations'],
    'Derived memory',
    'representations'
  )
  for (const entry of representations) {
    const representation = assertRecord(entry, 'Derived representation')
    requireString(representation, 'id', 'Derived representation')
    requireNumber(representation, 'confidence', 'Derived representation')
  }
  return value as DerivedMemoryResponse
}

function parseAgentMemories(value: unknown): AgentMemory[] {
  const memories = assertArray(value, 'Memories', 'items')
  for (const entry of memories) {
    const record = assertRecord(entry, 'Memory entry')
    requireString(record, 'id', 'Memory entry')
    requireString(record, 'project', 'Memory entry')
    requireString(record, 'content', 'Memory entry')
  }
  return value as AgentMemory[]
}

/**
 * The desktop bridge wraps the runtime's bare export array as
 * `{ memories, truncated }`; a bare array (an older bridge) is a complete page.
 */
function parseCanonicalMemoryPage(value: unknown): CanonicalMemoryPage {
  if (Array.isArray(value)) return { memories: parseAgentMemories(value), truncated: false }
  const record = assertRecord(value, 'Canonical memory page')
  return {
    memories: parseAgentMemories(record['memories']),
    truncated: requireBoolean(record, 'truncated', 'Canonical memory page'),
  }
}

function parseConsolidationState(value: unknown): {
  paused: boolean
  canControl: boolean
} {
  const record = assertRecord(value, 'Consolidation state')
  return {
    paused: requireBoolean(record, 'paused', 'Consolidation state'),
    canControl: requireBoolean(record, 'can_control', 'Consolidation state'),
  }
}
