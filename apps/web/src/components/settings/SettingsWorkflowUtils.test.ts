import { expect, test } from 'bun:test'
import { desktopSettings } from '../../test/fixtures'
import type { SourceSettings } from '../../types'
import {
  failedReadinessCheckLabels,
  jobGlyphState,
  keepDraftEdits,
  readinessCheckLabel,
  sourceSubtitle,
} from './SettingsWorkflowUtils'

const source = (overrides: Partial<SourceSettings>): SourceSettings => ({
  name: 'work-code',
  kind: 'filesystem',
  enabled: true,
  project: 'work',
  root: null,
  source: null,
  channels: [],
  repositories: [],
  servers: [],
  teams: [],
  team_names: [],
  communities: [],
  community_names: [],
  token_env: null,
  token_path: null,
  oauth_client_path: null,
  query: null,
  labels: [],
  max_content_chars: null,
  max_documents: null,
  max_bytes: null,
  max_duration_seconds: null,
  exclude: [],
  acl: [],
  editable: true,
  ...overrides,
})

test('readiness check ids read as sentence-case labels with acronyms kept', () => {
  expect(readinessCheckLabel('api-health')).toBe('API health')
  expect(readinessCheckLabel('embedding-health')).toBe('Embedding health')
  expect(readinessCheckLabel('query-api')).toBe('Query API')
  expect(readinessCheckLabel('shared-access-acl')).toBe('Shared access ACL')
  expect(readinessCheckLabel('sync')).toBe('Sync')
  expect(readinessCheckLabel('')).toBe('')
})

test('failed readiness checks are listed by label in scan order', () => {
  expect(
    failedReadinessCheckLabels([
      { name: 'api-health', passed: false },
      { name: 'embedding-health', passed: true },
      { name: 'backup-freshness', passed: false },
    ])
  ).toEqual(['API health', 'Backup freshness'])
  expect(failedReadinessCheckLabels([{ name: 'api-health', passed: true }])).toEqual([])
  expect(failedReadinessCheckLabels([])).toEqual([])
})

test('a cancelled job is neutral, not failed', () => {
  expect(jobGlyphState('succeeded')).toEqual({
    passed: true,
    cancelled: false,
    pending: false,
  })
  expect(jobGlyphState('failed')).toEqual({
    passed: false,
    cancelled: false,
    pending: false,
  })
  expect(jobGlyphState('cancelled')).toEqual({
    passed: false,
    cancelled: true,
    pending: false,
  })
  expect(jobGlyphState('running')).toEqual({
    passed: false,
    cancelled: false,
    pending: true,
  })
  expect(jobGlyphState('cancelling')).toEqual({
    passed: false,
    cancelled: false,
    pending: true,
  })
})

test('source subtitles describe what each connector points at', () => {
  expect(sourceSubtitle(source({ root: '/example/workspace' }))).toBe('/example/workspace')
  expect(sourceSubtitle(source({ root: null }))).toBe('No folder selected')
  expect(sourceSubtitle(source({ kind: 'external', root: null }))).toBe(
    'Command managed in the TOML file'
  )
  expect(sourceSubtitle(source({ kind: 'external', root: '/example/ignored' }))).toBe(
    'Command managed in the TOML file'
  )
  expect(sourceSubtitle(source({ kind: 'discord', servers: ['1'] }))).toBe('1 server selected')
  expect(sourceSubtitle(source({ kind: 'discord', servers: ['1', '2'] }))).toBe(
    '2 servers selected'
  )
  expect(sourceSubtitle(source({ kind: 'discord' }))).toBe('Discord account not connected')
  expect(sourceSubtitle(source({ kind: 'apple-notes' }))).toBe('All Apple Notes folders')
})

test('draft edits survive a save made elsewhere, field by field and source by source', () => {
  const first = source({ name: 'first' })
  const base = { ...desktopSettings, sources: [first] }
  const added = source({ name: 'added-elsewhere' })
  const next = {
    ...base,
    sources: [{ ...first, enabled: false }, added],
    query: { ...base.query, model: 'saved-model' },
  }
  const mine = source({ name: 'added-here' })
  const draft = {
    ...base,
    sources: [{ ...first, labels: ['mine'] }, mine],
    query: { ...base.query, result_limit: 3 },
  }
  const { settings, edited } = keepDraftEdits(draft, base, next)
  expect(edited).toBe(true)
  expect(settings.sources).toEqual([{ ...first, enabled: false, labels: ['mine'] }, mine, added])
  expect(settings.query).toEqual({ ...next.query, result_limit: 3 })
})

test('a removed source stays removed, whether the draft or the save removed it', () => {
  const [first, other, added] = ['first', 'other', 'added'].map((name) => source({ name }))
  const base = { ...desktopSettings, sources: [first, other] }
  const draft = { ...base, sources: [{ ...other, enabled: false }] }
  const next = { ...base, sources: [first, added] }
  expect(keepDraftEdits(draft, base, next).settings.sources).toEqual([added])
})

test('a draft without edits becomes the saved settings', () => {
  const draft = { ...desktopSettings, query: { ...desktopSettings.query } }
  const next = { ...desktopSettings, query: { ...desktopSettings.query, model: 'saved-model' } }
  expect(keepDraftEdits(draft, desktopSettings, next)).toEqual({ settings: next, edited: false })
})

test('a source changed from GitHub to another connector is not described by its old repositories', () => {
  expect(
    sourceSubtitle(source({ kind: 'slack', repositories: ['acme/app'], team_names: ['Acme'] }))
  ).toBe('Acme')
  expect(sourceSubtitle(source({ kind: 'gitlab', repositories: ['acme/app'] }))).toBe('acme/app')
})
