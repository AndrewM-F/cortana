import { describe, expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'

import { BUILTIN_CONNECTORS, connectorStatuses } from './connectorCatalog'
import type { ConfiguredSourceSummary, DesktopSourceJob } from './types'

function runtimeSourceKinds(): string[] {
  const config = readFileSync(
    resolve(import.meta.dir, '../../../crates/core/src/config.rs'),
    'utf8'
  )
  const list = /const SUPPORTED_SOURCE_KINDS: &\[&str\] = &\[([^\]]*)\];/.exec(config)?.[1]
  if (!list) throw new Error('SUPPORTED_SOURCE_KINDS not found in crates/core/src/config.rs')
  return [...list.matchAll(/"([^"]+)"/g)].map((match) => match[1]!)
}

function summary(
  name: string,
  overrides: Partial<ConfiguredSourceSummary> = {}
): ConfiguredSourceSummary {
  return {
    name,
    source: name,
    kind: 'slack',
    project: 'team',
    enabled: true,
    acl: [],
    max_documents: 10,
    max_bytes: 10,
    max_duration_seconds: 10,
    ...overrides,
  }
}

function job(
  source: string,
  status: DesktopSourceJob['status'],
  startedAt: number
): DesktopSourceJob {
  return {
    id: `${source}-${startedAt}`,
    operation: 'validation',
    source,
    kind: 'slack',
    project: 'team',
    acl: [],
    status,
    summary: status === 'failed' ? 'token expired' : 'ok',
    log: '',
    started_at_unix_seconds: startedAt,
    completed_at_unix_seconds: startedAt + 1,
    exit_code: status === 'failed' ? 1 : 0,
    retryable: true,
    writes_indexed_data: false,
    budget: null,
  }
}

function validation(status: 'succeeded' | 'failed', at: string, error: string | null = null) {
  return {
    source: 'chat',
    project: 'team',
    kind: 'slack',
    status,
    validated_at: at,
    documents: null,
    bytes: null,
    max_documents: 1,
    max_bytes: 1,
    max_seconds: 1,
    error,
  }
}

describe('connector catalog', () => {
  test('lists every built-in source kind the runtime supports', () => {
    const builtIn = runtimeSourceKinds().filter((kind) => kind !== 'external')
    expect(BUILTIN_CONNECTORS.map((connector): string => connector.kind).toSorted()).toEqual(
      builtIn.toSorted()
    )
  })

  test('marks connectors available, installed or failing from their sources', () => {
    const statuses = connectorStatuses(
      [
        { name: 'notes', kind: 'filesystem', project: 'team', enabled: true },
        { name: 'chat', kind: 'slack', project: 'team', enabled: true },
        { name: 'guild', kind: 'discord', project: 'team', enabled: true },
      ],
      [
        summary('chat', { validation: validation('failed', '2026-11-27T00:00:00Z', 'bad scope') }),
        summary('guild', {
          kind: 'discord',
          authorization: { method: 'discord_rpc', setup_required: false, authorized: false },
        }),
      ]
    )
    const byKind = new Map(statuses.map((status) => [status.manifest.kind, status]))
    expect(statuses).toHaveLength(BUILTIN_CONNECTORS.length)
    expect(byKind.get('filesystem')?.state).toBe('installed')
    expect(byKind.get('slack')?.state).toBe('failing')
    expect(byKind.get('slack')?.sources).toEqual([
      { name: 'chat', project: 'team', state: 'failing', error: 'bad scope' },
    ])
    expect(byKind.get('discord')?.state).toBe('failing')
    expect(byKind.get('discord')?.sources[0]?.state).toBe('needs-sign-in')
    expect(byKind.get('gmail')?.state).toBe('available')
    expect(byKind.get('gmail')?.sources).toEqual([])
  })

  test('the latest job decides over an older validation', () => {
    const sources = [{ name: 'chat', kind: 'slack', project: 'team', enabled: true }]
    const failedValidation = [
      summary('chat', { validation: validation('failed', '2026-11-27T00:00:00Z', 'old') }),
    ]
    const after = Date.parse('2026-11-27T01:00:00Z') / 1000
    const before = Date.parse('2026-11-26T01:00:00Z') / 1000
    const slack = (jobs: DesktopSourceJob[]) =>
      connectorStatuses(sources, failedValidation, jobs).find(
        (status) => status.manifest.kind === 'slack'
      )!
    expect(slack([job('chat', 'succeeded', after)]).state).toBe('installed')
    expect(slack([job('chat', 'succeeded', before)]).state).toBe('failing')
    const failedJob = slack([job('chat', 'succeeded', before), job('chat', 'failed', after)])
    expect(failedJob.sources[0]).toMatchObject({ state: 'failing', error: 'token expired' })
    // A job in another workspace does not touch this source.
    expect(slack([{ ...job('chat', 'succeeded', after), project: 'elsewhere' }]).state).toBe(
      'failing'
    )
  })

  test('a disabled source is installed but paused', () => {
    const [filesystem] = connectorStatuses([
      { name: 'notes', kind: 'filesystem', project: 'team', enabled: false },
    ])
    expect(filesystem?.state).toBe('installed')
    expect(filesystem?.sources[0]?.state).toBe('paused')
  })
})
