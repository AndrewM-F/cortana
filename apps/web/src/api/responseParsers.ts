//! Boundary parsers for the highest-traffic server and desktop responses.
//!
//! Complements `graphResponse.ts`: each parser validates the envelope and the
//! fields the render path branches on, so a malformed payload (proxy error
//! page, envelope drift, partial object) throws `ResponseShapeError` at the
//! boundary instead of crashing the render tree with `undefined` reads.

import type {
  AnswerResponse,
  ContextBundle,
  BrainDocument,
  BrainDocumentPage,
  BrainDocumentSummary,
  BrainStatus,
  DerivedMemoryResponse,
  DesktopInstallJob,
  DesktopVaultExport,
  AuditEvent,
  DesktopReadiness,
  DesktopSchedule,
  DesktopServiceReport,
  DesktopSettings,
  DesktopSourceJob,
  ReflectResponse,
} from '../types'
import {
  DERIVED_MEMORY_CONTRACT_VERSION,
  isContextBundleV1,
  isNonnegativeSafeInteger,
} from './contracts'
import {
  assertArray,
  assertRecord,
  ResponseShapeError,
  optionalString,
  requireBoolean,
  requireLiteral,
  requireNumber,
  requireString,
} from './responseValidation'

function parseDocumentSummary(value: unknown, label: string): BrainDocumentSummary {
  const record = assertRecord(value, label)
  return {
    id: requireString(record, 'id', label),
    source: requireString(record, 'source', label),
    source_id: requireString(record, 'source_id', label),
    title: requireString(record, 'title', label),
    uri: optionalString(record, 'uri', label),
    updated_at: requireString(record, 'updated_at', label),
    project: requireString(record, 'project', label),
    chunk_count: requireNumber(record, 'chunk_count', label),
    content_chars: requireNumber(record, 'content_chars', label),
  }
}

export function parseBrainStatus(value: unknown): BrainStatus {
  const record = assertRecord(value, 'Status')
  optionalString(record, 'index_generation', 'Status')
  const query = assertRecord(record['query'], 'Status query')
  const ingestion = assertRecord(record['ingestion'], 'Status ingestion')
  requireString(ingestion, 'mode', 'Status')
  const memory = assertRecord(record['memory'], 'Status memory')
  assertArray(record['sources'], 'Status', 'sources')
  assertArray(record['sync_runs'], 'Status', 'sync_runs')
  assertArray(record['workspaces'], 'Status', 'workspaces')
  requireLiteral(query, 'mode', ['extractive', 'synthesized'], 'Status')
  requireNumber(memory, 'active', 'Status')
  return value as BrainStatus
}

export function parseBrainDocumentPage(value: unknown): BrainDocumentPage {
  const record = assertRecord(value, 'Document list')
  const documents = assertArray(record['documents'], 'Document list', 'documents')
  for (const entry of documents) parseDocumentSummary(entry, 'Document list entry')
  if (record['next_cursor'] !== null && typeof record['next_cursor'] !== 'string') {
    throw new ResponseShapeError('Document list', 'next_cursor must be a string or null')
  }
  return value as BrainDocumentPage
}

export function parseBrainDocument(value: unknown): BrainDocument {
  const record = assertRecord(value, 'Document')
  parseDocumentSummary(value, 'Document')
  requireString(record, 'content', 'Document')
  assertRecord(record['metadata'], 'Document metadata')
  assertArray(record['acl'], 'Document', 'acl')
  assertArray(record['backlinks'], 'Document', 'backlinks')
  assertArray(record['surrounding'], 'Document', 'surrounding')
  requireBoolean(record, 'truncated', 'Document')
  return value as BrainDocument
}

export function parseAnswerResponse(value: unknown): AnswerResponse {
  const record = assertRecord(value, 'Answer')
  requireString(record, 'query', 'Answer')
  requireString(record, 'answer', 'Answer')
  assertArray(record['evidence'], 'Answer', 'evidence')
  const plan = assertRecord(record['plan'], 'Answer plan')
  assertArray(plan['queries'], 'Answer plan', 'queries')
  requireBoolean(plan, 'model_generated', 'Answer')
  requireLiteral(record, 'mode', ['extractive', 'synthesized'], 'Answer')
  requireBoolean(record, 'cached', 'Answer')
  requireNumber(record, 'latency_ms', 'Answer')
  assertArray(record['warnings'], 'Answer', 'warnings')
  if (record['provenance'] != null) {
    const provenance = assertRecord(record['provenance'], 'Answer provenance')
    requireString(provenance, 'runtime', 'Answer provenance')
    optionalString(provenance, 'answer_model', 'Answer provenance')
    optionalString(provenance, 'planner_model', 'Answer provenance')
    optionalString(provenance, 'index_generation', 'Answer provenance')
  }
  return value as AnswerResponse
}

export function parseContextBundle(value: unknown): ContextBundle {
  const record = assertRecord(value, 'Context bundle')
  if (
    (record['contract_version'] !== undefined ||
      record['retrieval_contract_version'] !== undefined) &&
    !isContextBundleV1(record)
  ) {
    throw new ResponseShapeError(
      'Context bundle',
      'unsupported version or invalid pinning metadata'
    )
  }
  requireString(record, 'query', 'Context bundle')
  requireString(record, 'context', 'Context bundle')
  assertArray(record['evidence'], 'Context bundle', 'evidence')
  const metrics = assertRecord(record['metrics'], 'Context bundle metrics')
  requireNumber(metrics, 'included', 'Context bundle')
  return value as ContextBundle
}

/** Derived memory review body (`GET /v1/memory/derived`, Desktop `brain_memory_derived`). */
export function parseDerivedMemoryResponse(value: unknown): DerivedMemoryResponse {
  const record = assertRecord(value, 'Derived memory')
  const version = requireString(record, 'contract_version', 'Derived memory')
  if (version !== DERIVED_MEMORY_CONTRACT_VERSION) {
    throw new ResponseShapeError('Derived memory', `unsupported contract version ${version}`)
  }
  requireNumber(record, 'memory_revision', 'Derived memory')
  if (!isNonnegativeSafeInteger(record['memory_revision'])) {
    throw new ResponseShapeError('Derived memory', 'memory_revision is not a safe integer')
  }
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

export function parseReflectResponse(value: unknown): ReflectResponse {
  const record = assertRecord(value, 'Reflection')
  requireString(record, 'contract_version', 'Reflection')
  requireString(record, 'request_digest', 'Reflection')
  requireLiteral(
    record,
    'status',
    ['completed', 'fallback', 'provider_unavailable', 'provider_failed', 'deadline_exceeded'],
    'Reflection'
  )
  requireString(record, 'objective', 'Reflection')
  requireNumber(record, 'memory_revision', 'Reflection')
  const provider = assertRecord(record['provider'], 'Reflection provider')
  requireLiteral(
    provider,
    'policy',
    ['deterministic-only', 'prefer-provider', 'require-provider'],
    'Reflection'
  )
  assertArray(record['claims'], 'Reflection', 'claims')
  return value as ReflectResponse
}

export function parseDesktopSettings(value: unknown): DesktopSettings {
  const record = assertRecord(value, 'Settings')
  requireString(record, 'config_path', 'Settings')
  requireString(record, 'secret_file_path', 'Settings')
  requireBoolean(record, 'needs_setup', 'Settings')
  assertArray(record['workspaces'], 'Settings', 'workspaces')
  assertArray(record['sources'], 'Settings', 'sources')
  return value as DesktopSettings
}

export function parseDesktopServiceReport(value: unknown): DesktopServiceReport {
  const record = assertRecord(value, 'Services')
  requireString(record, 'platform', 'Services')
  requireBoolean(record, 'supported', 'Services')
  const services = assertArray(record['services'], 'Services', 'services')
  for (const entry of services) {
    const service = assertRecord(entry, 'Service entry')
    requireString(service, 'name', 'Service entry')
    requireBoolean(service, 'installed', 'Service entry')
  }
  return value as DesktopServiceReport
}

export function parseDesktopReadiness(value: unknown): DesktopReadiness {
  const record = assertRecord(value, 'Readiness')
  requireNumber(record, 'scanned_at_unix_seconds', 'Readiness')
  requireString(record, 'platform', 'Readiness')
  requireBoolean(record, 'tools_ready', 'Readiness')
  const core = assertRecord(record['core'], 'Readiness core')
  requireBoolean(core, 'passed', 'Readiness')
  return value as DesktopReadiness
}

export function parseDesktopSchedule(value: unknown): DesktopSchedule {
  const record = assertRecord(value, 'Schedule')
  requireNumber(record, 'sync_interval_seconds', 'Schedule')
  requireNumber(record, 'backup_interval_seconds', 'Schedule')
  return value as DesktopSchedule
}

export function parseDesktopSourceJob(value: unknown): DesktopSourceJob {
  const record = assertRecord(value, 'Source job')
  requireString(record, 'id', 'Source job')
  requireString(record, 'operation', 'Source job')
  requireString(record, 'status', 'Source job')
  requireString(record, 'summary', 'Source job')
  requireNumber(record, 'started_at_unix_seconds', 'Source job')
  return value as DesktopSourceJob
}

export function parseAuditEvents(value: unknown): AuditEvent[] {
  const events = assertArray(value, 'Audit', 'events')
  for (const entry of events) assertRecord(entry, 'Audit event')
  return value as AuditEvent[]
}

const JOB_STATUSES = ['running', 'cancelling', 'succeeded', 'failed', 'cancelled'] as const

export function parseDesktopVaultExport(value: unknown): DesktopVaultExport {
  const record = assertRecord(value, 'Vault export')
  requireString(record, 'id', 'Vault export')
  requireLiteral(record, 'status', JOB_STATUSES, 'Vault export')
  return value as DesktopVaultExport
}

export function parseDesktopInstallJob(value: unknown): DesktopInstallJob {
  const record = assertRecord(value, 'Installer job')
  requireString(record, 'id', 'Installer job')
  requireString(record, 'tool', 'Installer job')
  requireLiteral(record, 'status', JOB_STATUSES, 'Installer job')
  requireString(record, 'summary', 'Installer job')
  requireNumber(record, 'started_at_unix_seconds', 'Installer job')
  return value as DesktopInstallJob
}
