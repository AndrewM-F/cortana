// Shared harness for the desktop App suites (App.desktop.*.test.tsx): the mocked
// desktop API and its recorded state, the per-test reset, fixtures and the
// navigation helpers. Importing it registers the API module mock, so each suite
// runs in its own Bun process (see scripts/ci/run-js-tests.ts).
import { isActionDisabled } from './actionState'
import { act } from './act'
import { afterEach, expect, mock } from 'bun:test'
import { cleanup, fireEvent, screen, waitFor, within } from './render'
import { demoStatus } from '../demo/demo'
import {
  desktopAuditEvents,
  desktopInfo,
  desktopSettings,
  desktopUpdate,
  runtimeAuditEvents,
} from './fixtures'
import type {
  AnswerResponse,
  BrainGraphPage,
  DesktopServiceReport,
  DesktopDatabaseActionResult,
  DesktopSettings,
  DesktopPortableSettings,
  DesktopSettingsExport,
  DesktopSettingsImport,
  DesktopSettingsUpdate,
  DesktopVaultExport,
  DesktopSourceJob,
  DesktopInstallJob,
  DesktopUpdate,
  SourceSettings,
} from '../types'
import { pollIntervals } from '../pollIntervals'

// The suites drive the shell's real pollers; a short cadence lets each poll land within a few
// milliseconds instead of the production second.
Object.assign(pollIntervals, {
  sourceJobMs: 25,
  installerMs: 25,
  updateProgressMs: 25,
  updateDialogMs: 25,
  standaloneSourceJobMs: 25,
  standaloneInstallerMs: 25,
})

// The footer label tracks the installed desktop version; the fixture derives
// it from package.json so this matcher cannot drift from the release.
const escapeRegExp = (value: string) => value.replace(/[.*+?^${}()|[\\]\\\\]/g, '\\$&')
export const updatesButtonName = new RegExp(
  `Cortana ${escapeRegExp(desktopInfo.desktop_version)} · Updates`
)
afterEach(async () => {
  await act(async () => {
    // Unmount before flushing pending work so the shell's polling effects are
    // cancelled before a late promise can update the next test's renderer.
    cleanup()
    await new Promise((resolve) => setTimeout(resolve, 0))
    await Promise.resolve()
    await Promise.resolve()
    await Promise.resolve()
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
})
afterEach(() => {
  window.localStorage.removeItem('cortana.workspace-selection.v1')
  window.localStorage.removeItem('cortana.source-selection.v1')
  window.localStorage.removeItem('cortana.workspace-themes.v1')
  window.localStorage.removeItem('cortana.device-theme.v1')
  window.localStorage.removeItem('cortana.appearance')
  state.getDocumentsCalls = []
  state.answer = null
  state.recoveredSourceJobs = []
  state.getGraphCalls = 0
  state.graphResult = null
  state.saveSettingsCalls = 0
  state.applySettingsUpdate = false
  state.lastSettingsUpdate = null
  state.exportDesktopSettingsCalls = 0
  state.importDesktopSettingsCalls = 0
  state.vaultExportStartCalls = []
  state.vaultExportStatusCalls = 0
  state.vaultExportCancelCalls = 0
  state.databaseBackupCalls = 0
  state.databaseRestoreCalls = 0
  state.databaseBackupResult = {
    action: 'backup',
    path: '/tmp/cortana-backup.sqlite3',
    bytes: 4096,
    detail: 'backup verified',
  }
  state.databaseRestoreResult = {
    action: 'restore',
    path: '/tmp/cortana-backup.sqlite3',
    bytes: 4096,
    detail: 'database restored',
  }
  state.exportDesktopSettingsResult = {
    path: '/tmp/cortana-settings.toml',
    format_version: 2,
    secrets_included: false,
    omitted_external_sources: [],
  }
  state.importDesktopSettingsResult = {
    path: '/tmp/imported-cortana-settings.toml',
    format_version: 2,
    secrets_included: false,
    preserved_external_sources: [],
    settings: buildImportedSettings('/tmp/imported-runtime-dir'),
  }
  state.getDesktopServicesCalls = 0
  state.getDesktopSettingsCalls = 0
  state.deferDesktopSettings = false
  state.deferredDesktopSettings = []
  state.getDesktopUpdateCalls = 0
  state.getDesktopUpdateChannelCalls = 0
  state.updateChannel = 'stable'
  state.saveDesktopUpdateChannelCalls = []
  state.deferDesktopUpdateChannelSave = false
  state.deferredDesktopUpdateChannelSaves = []
  state.desktopUpdateChannelSaveError = null
  state.checkDesktopUpdateCalls = 0
  state.checkedUpdateChannels = []
  state.desktopUpdateCheckError = null
  state.auditError = null
  state.desktopUpdateSnapshot = null
  state.installDesktopUpdateCalls = 0
  state.lastInstallDesktopUpdate = null
  state.installDesktopUpdateError = null
  state.installDesktopUpdateFailureSnapshot = null
  state.cancelDesktopUpdateCalls = 0
  state.deferDesktopUpdateInstall = false
  state.deferredDesktopUpdateInstall = []
  state.serviceStatusError = null
  state.serviceSyncInstallCalls = 0
  state.schedule = {
    sync_interval_seconds: 900,
    backup_interval_seconds: 86400,
  }
  state.scheduleGetCalls = 0
  state.scheduleSaveCalls = 0
  state.openSecretFileCalls = 0
  state.embeddingMigrationCalls = []
  state.openUrlCalls = []
  state.openUrlError = null
  state.pickedPath = null
  state.pickedPaths = []
  state.pathPickerCalls = []
  state.authorizationCalls = []
  state.emptiedRemovalCalls = []
  state.connectionCheckCalls = []
})

// Desktop-mode App: the desktop bridge is mocked with resolved local settings,
// info, and audit sources so the settings/audit navigation is exercised.
export const realApi = await import('../api/api')
export const workSource: SourceSettings = {
  name: 'work-code',
  kind: 'filesystem',
  enabled: true,
  project: 'work',
  root: '/Users/you/code',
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
}
export const googleSource: SourceSettings = {
  ...workSource,
  name: 'personal-drive',
  kind: 'google-drive',
  project: 'personal',
  root: null,
  token_env: 'GOOGLE_TOKEN_JSON',
  token_path: '/Users/you/.config/cortana/google-token.json',
  oauth_client_path: '/Users/you/Downloads/google-oauth-client.json',
}
export const googleEnvOnlySource: SourceSettings = {
  ...googleSource,
  token_path: null,
}
export const buildImportedSettings = (dataDir: string): DesktopPortableSettings => ({
  ...desktopSettings,
  runtime: {
    ...desktopSettings.runtime,
    data_dir: dataDir,
  },
})
export const state = {
  settings: desktopSettings as DesktopSettings,
  sourceJob: null as DesktopSourceJob | null,
  recoveredSourceJobs: [] as DesktopSourceJob[],
  sourceCancelError: null as Error | null,
  authorizationCalls: [] as string[],
  emptiedRemovalCalls: [] as string[],
  connectionCheckCalls: [] as string[],
  embeddingMigrationCalls: [] as string[],
  openUrlCalls: [] as string[],
  openUrlError: null as Error | null,
  getDocumentsCalls: [] as Array<{
    workspace: string | undefined
    source: string | undefined
    query: string | undefined
    cursor: string | null | undefined
  }>,
  getGraphCalls: 0,
  graphResult: null as BrainGraphPage | Error | null,
  statusCalls: 0,
  getDesktopSettingsCalls: 0,
  deferDesktopSettings: false,
  deferredDesktopSettings: [] as Array<(settings: DesktopSettings) => void>,
  getDesktopServicesCalls: 0,
  getDesktopUpdateCalls: 0,
  getDesktopUpdateChannelCalls: 0,
  updateChannel: 'stable' as 'stable' | 'pre-release',
  saveDesktopUpdateChannelCalls: [] as string[],
  deferDesktopUpdateChannelSave: false,
  deferredDesktopUpdateChannelSaves: [] as Array<(channel: 'stable' | 'pre-release') => void>,
  desktopUpdateChannelSaveError: null as Error | null,
  checkDesktopUpdateCalls: 0,
  checkedUpdateChannels: [] as string[],
  desktopUpdateCheckError: null as Error | null,
  auditError: null as Error | null,
  desktopUpdateSnapshot: null as DesktopUpdate | null,
  installDesktopUpdateCalls: 0,
  lastInstallDesktopUpdate: null as {
    expectedVersion: string
    restart: boolean
  } | null,
  installDesktopUpdateError: null as Error | null,
  // The snapshot the native updater reports after a rejected install.
  installDesktopUpdateFailureSnapshot: null as DesktopUpdate | null,
  cancelDesktopUpdateCalls: 0,
  deferDesktopUpdateInstall: false,
  deferredDesktopUpdateInstall: [] as Array<(update: DesktopUpdate) => void>,
  serviceStatusError: null as Error | null,
  saveSettingsCalls: 0,
  applySettingsUpdate: false,
  lastSettingsUpdate: null as DesktopSettingsUpdate | null,
  exportDesktopSettingsCalls: 0,
  importDesktopSettingsCalls: 0,
  exportDesktopSettingsResult: {
    path: '/tmp/cortana-settings.toml',
    format_version: 2,
    secrets_included: false,
    omitted_external_sources: [],
  } as DesktopSettingsExport,
  importDesktopSettingsResult: {
    path: '/tmp/imported-cortana-settings.toml',
    format_version: 2,
    secrets_included: false,
    preserved_external_sources: [],
    settings: buildImportedSettings('/tmp/imported-runtime-dir'),
  } as DesktopSettingsImport,
  vaultExportStartCalls: [] as Array<{
    workspaces: string[]
    dryRun: boolean
  }>,
  vaultExportStatusCalls: 0,
  vaultExportCancelCalls: 0,
  vaultExportResult: {
    id: 'vault-1-1',
    status: 'succeeded',
    phase: 'complete',
    workspaces: ['work', 'personal'],
    output: '/tmp/Cortana Vault',
    dry_run: false,
    documents_completed: 2,
    files_written: 2,
    started_at_unix_seconds: 1,
    completed_at_unix_seconds: 2,
    report: {
      output: '/tmp/Cortana Vault',
      workspaces: ['work', 'personal'],
      documents: 2,
      content_rewrites: 2,
      unchanged_documents: 0,
      deleted_documents: 0,
      dry_run: false,
      files: ['/tmp/Cortana Vault/work/notes/one.md'],
      files_truncated: false,
      previous_vault: null,
    },
    error: null,
  } as DesktopVaultExport,
  databaseBackupCalls: 0,
  databaseRestoreCalls: 0,
  databaseBackupResult: {
    action: 'backup',
    path: '/tmp/cortana-backup.sqlite3',
    bytes: 4096,
    detail: 'backup verified',
  } as DesktopDatabaseActionResult,
  databaseRestoreResult: {
    action: 'restore',
    path: '/tmp/cortana-backup.sqlite3',
    bytes: 4096,
    detail: 'database restored',
  } as DesktopDatabaseActionResult,
  serviceInstallCalls: 0,
  serviceSyncInstallCalls: 0,
  schedule: {
    sync_interval_seconds: 900,
    backup_interval_seconds: 86400,
  },
  scheduleGetCalls: 0,
  scheduleSaveCalls: 0,
  serviceRestartCalls: 0,
  openSecretFileCalls: 0,
  pickedPath: null as string | null,
  pickedPaths: [] as string[],
  pathPickerCalls: [] as string[],
  serviceAction: null as (() => Promise<DesktopServiceReport>) | null,
  status: null as (() => Promise<typeof demoStatus>) | null,
  answer: null as (() => Promise<AnswerResponse>) | null,
  readinessScan: null as
    | (() => Promise<Awaited<ReturnType<typeof realApi.scanDesktopReadiness>>>)
    | null,
  installerJob: null as DesktopInstallJob | null,
}
export const serviceReport: DesktopServiceReport = {
  platform: 'macos',
  supported: true,
  services: [
    {
      name: 'embedding',
      label: 'ai.cortana.embedding',
      installed: false,
      loaded: false,
      state: null,
      pid: null,
      last_exit_status: null,
    },
    {
      name: 'server',
      label: 'ai.cortana.server',
      installed: false,
      loaded: false,
      state: null,
      pid: null,
      last_exit_status: null,
    },
    {
      name: 'sync',
      label: 'ai.cortana.sync',
      installed: false,
      loaded: false,
      state: null,
      pid: null,
      last_exit_status: null,
    },
    {
      name: 'backup',
      label: 'ai.cortana.backup',
      installed: false,
      loaded: false,
      state: null,
      pid: null,
      last_exit_status: null,
    },
  ],
}
export const installedServiceReport: DesktopServiceReport = {
  ...serviceReport,
  services: serviceReport.services.map((service) =>
    service.name === 'sync'
      ? service
      : {
          ...service,
          installed: true,
          loaded: true,
          state: 'running',
        }
  ),
}
const syncInstalledServiceReport: DesktopServiceReport = {
  ...serviceReport,
  services: serviceReport.services.map((service) => ({
    ...service,
    installed: true,
    loaded: true,
    state: 'running',
  })),
}
const apiMock = {
  isDesktopApp: true,
  isDemoMode: false,
  getStatus: () => {
    state.statusCalls += 1
    return Promise.resolve(state.status ? state.status() : demoStatus)
  },
  getDocuments: (workspace?: string, source?: string, query?: string, cursor?: string | null) => {
    state.getDocumentsCalls.push({
      workspace,
      source,
      query,
      cursor,
    })
    return Promise.resolve({
      documents: [],
      next_cursor: null,
    })
  },
  getGraph: () => {
    state.getGraphCalls += 1
    if (state.graphResult instanceof Error) return Promise.reject(state.graphResult)
    if (state.graphResult) return Promise.resolve(state.graphResult)
    return Promise.resolve({
      nodes: [],
      edges: [],
      next_cursor: null,
    })
  },
  getAnswer: () =>
    state.answer ? state.answer() : Promise.reject(new Error('Answer request failed (503)')),
  getDocument: () => Promise.reject(new Error('Document unavailable')),
  getContext: () => Promise.reject(new Error('Context retrieval failed (503)')),
  getDesktopSettings: () => {
    state.getDesktopSettingsCalls += 1
    if (state.deferDesktopSettings) {
      return new Promise<DesktopSettings>((resolve) => {
        state.deferredDesktopSettings.push(resolve)
      })
    }
    return Promise.resolve(state.settings)
  },
  saveDesktopSettings: (update: DesktopSettingsUpdate) => {
    state.saveSettingsCalls += 1
    state.lastSettingsUpdate = update
    if (update.revision !== state.settings.revision)
      return Promise.reject(
        new Error('Settings changed outside this window, so nothing was saved.')
      )
    if (state.applySettingsUpdate) {
      state.settings = {
        ...state.settings,
        ...update,
        secrets: state.settings.secrets,
      }
    }
    return Promise.resolve(state.settings)
  },
  getDesktopInfo: () => Promise.resolve(desktopInfo),
  setDesktopAutostart: (enabled: boolean) =>
    Promise.resolve({
      ...desktopInfo,
      autostart_enabled: enabled,
    }),
  getDesktopSchedule: () => {
    state.scheduleGetCalls += 1
    return Promise.resolve(state.schedule)
  },
  saveDesktopSchedule: (schedule: {
    sync_interval_seconds: number
    backup_interval_seconds: number
  }) => {
    state.scheduleSaveCalls += 1
    state.schedule = schedule
    return Promise.resolve(schedule)
  },
  getDesktopServices: () => {
    state.getDesktopServicesCalls += 1
    if (state.serviceStatusError) return Promise.reject(state.serviceStatusError)
    return Promise.resolve(serviceReport)
  },
  openDesktopSecretFile: () => {
    state.openSecretFileCalls += 1
    return Promise.resolve()
  },
  getDesktopSourceJobs: () => Promise.resolve(state.recoveredSourceJobs),
  installDesktopServices: () => {
    state.serviceInstallCalls += 1
    return Promise.resolve(installedServiceReport)
  },
  installDesktopSyncService: () => {
    state.serviceSyncInstallCalls += 1
    return Promise.resolve(syncInstalledServiceReport)
  },
  runDesktopServicesActionAll: (action: 'start' | 'stop' | 'restart') => {
    if (action === 'restart') state.serviceRestartCalls += 1
    return state.serviceAction ? state.serviceAction() : Promise.resolve(installedServiceReport)
  },
  runDesktopServiceAction: () => Promise.resolve(installedServiceReport),
  installDesktopUpdate: (expectedVersion: string, restart: boolean) => {
    state.installDesktopUpdateCalls += 1
    state.lastInstallDesktopUpdate = {
      expectedVersion,
      restart,
    }
    if (state.installDesktopUpdateError) {
      if (state.installDesktopUpdateFailureSnapshot) {
        state.desktopUpdateSnapshot = state.installDesktopUpdateFailureSnapshot
      }
      return Promise.reject(state.installDesktopUpdateError)
    }
    if (state.deferDesktopUpdateInstall) {
      return new Promise<DesktopUpdate>((resolve) => {
        state.deferredDesktopUpdateInstall.push(resolve)
      })
    }
    return Promise.resolve({
      ...desktopUpdate,
      phase: 'installed',
      restart_required: true,
    })
  },
  cancelDesktopUpdate: () => {
    state.cancelDesktopUpdateCalls += 1
    return Promise.resolve({
      ...desktopUpdate,
      phase: 'cancelled',
    })
  },
  getDesktopUpdateChannel: () => {
    state.getDesktopUpdateChannelCalls += 1
    return Promise.resolve(state.updateChannel)
  },
  saveDesktopUpdateChannel: (channel: 'stable' | 'pre-release') => {
    state.saveDesktopUpdateChannelCalls.push(channel)
    if (state.desktopUpdateChannelSaveError) {
      return Promise.reject(state.desktopUpdateChannelSaveError)
    }
    if (state.deferDesktopUpdateChannelSave) {
      return new Promise<'stable' | 'pre-release'>((resolve) => {
        state.deferredDesktopUpdateChannelSaves.push((saved) => {
          state.updateChannel = saved
          resolve(saved)
        })
      })
    }
    state.updateChannel = channel
    return Promise.resolve(channel)
  },
  checkDesktopUpdate: () => {
    state.checkDesktopUpdateCalls += 1
    state.checkedUpdateChannels.push(state.updateChannel)
    if (state.desktopUpdateCheckError && state.updateChannel === 'pre-release') {
      return Promise.reject(state.desktopUpdateCheckError)
    }
    const available_version = state.updateChannel === 'pre-release' ? '10.0.0-daily.1' : '9.9.9'
    return Promise.resolve({ ...desktopUpdate, available_version })
  },
  getRuntimeAudit: (limit: number) =>
    state.auditError
      ? Promise.reject(state.auditError)
      : Promise.resolve(runtimeAuditEvents.slice(0, limit)),
  getDesktopAudit: (limit: number) =>
    state.auditError
      ? Promise.reject(state.auditError)
      : Promise.resolve(desktopAuditEvents.slice(0, limit)),
  getDesktopUpdate: () => {
    state.getDesktopUpdateCalls += 1
    return Promise.resolve(state.desktopUpdateSnapshot ?? desktopUpdate)
  },
  exportDesktopSettings: () => {
    state.exportDesktopSettingsCalls += 1
    return Promise.resolve(state.exportDesktopSettingsResult)
  },
  importDesktopSettings: () => {
    state.importDesktopSettingsCalls += 1
    return Promise.resolve(state.importDesktopSettingsResult)
  },
  startDesktopVaultExport: (workspaces: string[], dryRun: boolean) => {
    state.vaultExportStartCalls.push({
      workspaces,
      dryRun,
    })
    return Promise.resolve({
      ...state.vaultExportResult,
      dry_run: dryRun,
      report: state.vaultExportResult.report
        ? {
            ...state.vaultExportResult.report,
            dry_run: dryRun,
          }
        : null,
    })
  },
  getDesktopVaultExport: () => {
    state.vaultExportStatusCalls += 1
    return Promise.resolve(state.vaultExportResult)
  },
  cancelDesktopVaultExport: () => {
    state.vaultExportCancelCalls += 1
    return Promise.resolve({
      ...state.vaultExportResult,
      status: 'cancelling' as const,
      phase: 'cancelling',
      report: null,
    })
  },
  backupDesktopDatabase: () => {
    state.databaseBackupCalls += 1
    return Promise.resolve(state.databaseBackupResult)
  },
  restoreDesktopDatabase: () => {
    state.databaseRestoreCalls += 1
    return Promise.resolve(state.databaseRestoreResult)
  },
  scanDesktopReadiness: () =>
    state.readinessScan
      ? state.readinessScan()
      : Promise.resolve({
          scanned_at_unix_seconds: 1785000000,
          platform: 'macos',
          tools_ready: false,
          core: null,
          core_error: null,
          tools: [
            {
              id: 'uv',
              label: 'uv',
              required: true,
              available: false,
              path: null,
              version: null,
              install_supported: true,
              detail: 'uv is not installed',
            },
          ],
        }),
  migrateDesktopEmbeddingGeneration: (from: string) => {
    state.embeddingMigrationCalls.push(from)
    return Promise.resolve('embedding generation migrated')
  },
  openDesktopUrl: (url: string) => {
    state.openUrlCalls.push(url)
    if (state.openUrlError) return Promise.reject(state.openUrlError)
    return Promise.resolve()
  },
  startDesktopInstaller: (tool: string) => {
    state.installerJob = {
      id: 'install-1',
      tool,
      status: 'running',
      summary: `Installing ${tool}`,
      log: '',
      started_at_unix_seconds: 1785000000,
      completed_at_unix_seconds: null,
      exit_code: null,
      retryable: false,
    }
    return Promise.resolve(state.installerJob)
  },
  getDesktopInstaller: () =>
    state.installerJob
      ? Promise.resolve(state.installerJob)
      : Promise.reject(new Error('installation job was not found')),
  cancelDesktopInstaller: () => {
    if (state.installerJob)
      state.installerJob = {
        ...state.installerJob,
        status: 'cancelling',
      }
    return Promise.resolve(state.installerJob!)
  },
  startDesktopSourceValidation: (source: string) => {
    const job: DesktopSourceJob = {
      id: 'job-validate-1',
      operation: 'validation',
      source,
      kind: 'filesystem',
      project: 'work',
      acl: ['work'],
      status: 'running',
      summary: 'Validating source work-code…',
      log: '',
      started_at_unix_seconds: 1785000000,
      completed_at_unix_seconds: null,
      exit_code: null,
      retryable: false,
      writes_indexed_data: false,
      budget: null,
    }
    state.sourceJob = job
    return Promise.resolve(job)
  },
  startDesktopSourceConnectionCheck: (source: string) => {
    state.connectionCheckCalls.push(source)
    const job: DesktopSourceJob = {
      id: 'job-connection-check-1',
      operation: 'connection-check',
      source,
      kind: 'filesystem',
      project: 'work',
      acl: ['work'],
      status: 'running',
      summary: 'Checking source credentials and connection.',
      log: '',
      started_at_unix_seconds: 1785000000,
      completed_at_unix_seconds: null,
      exit_code: null,
      retryable: false,
      writes_indexed_data: false,
      budget: null,
    }
    state.sourceJob = job
    return Promise.resolve(job)
  },
  startDesktopEmptiedRemoval: (source: string) => {
    state.emptiedRemovalCalls.push(source)
    const job: DesktopSourceJob = {
      id: 'job-document-removal-1',
      operation: 'document-removal',
      source,
      kind: 'filesystem',
      project: 'work',
      acl: ['work'],
      status: 'running',
      summary: 'Checking the source again.',
      log: '',
      started_at_unix_seconds: 1785000000,
      completed_at_unix_seconds: null,
      exit_code: null,
      retryable: false,
      writes_indexed_data: true,
      budget: null,
    }
    state.sourceJob = job
    return Promise.resolve(job)
  },
  startDesktopSourceAuthorization: (source: string) => {
    state.authorizationCalls.push(source)
    const job: DesktopSourceJob = {
      id: 'job-authorize-1',
      operation: 'authorization',
      source,
      kind: 'google-drive',
      project: 'personal',
      acl: ['personal'],
      status: 'running',
      summary: 'Waiting for Google authorization in the system browser.',
      log: '',
      started_at_unix_seconds: 1785000000,
      completed_at_unix_seconds: null,
      exit_code: null,
      retryable: false,
      writes_indexed_data: false,
      budget: null,
    }
    state.sourceJob = job
    return Promise.resolve(job)
  },
  startDesktopSourceTrialSync: () => Promise.reject(new Error('trial sync unavailable')),
  openDesktopSourceSetup: () => Promise.reject(new Error('source setup unavailable')),
  listDesktopGithubRepositories: () =>
    Promise.resolve({
      truncated: false,
      repositories: [],
    }),
  listDesktopDiscordChannels: () => Promise.reject(new Error('Discord channels unavailable')),
  listDesktopDiscordServers: () => Promise.reject(new Error('Discord servers unavailable')),
  listDesktopSlackWorkspaces: () => Promise.reject(new Error('Slack workspaces unavailable')),
  listDesktopBuzzCommunities: () => Promise.reject(new Error('Buzz communities unavailable')),
  listDesktopProviderModels: (kind: 'embedding' | 'query') =>
    Promise.resolve({
      kind,
      provider: 'local',
      models: [],
      truncated: false,
    }),
  pickDesktopPath: (kind: string) => {
    state.pathPickerCalls.push(kind)
    return Promise.resolve(state.pickedPaths.shift() ?? state.pickedPath)
  },
  planDesktopInitialSync: () => Promise.reject(new Error('initial sync unavailable')),
  startDesktopInitialSync: () => Promise.reject(new Error('initial sync unavailable')),
  getDesktopSourceValidation: (id: string) => {
    if (!state.sourceJob || state.sourceJob.id !== id) {
      return Promise.reject(new Error('source job was not found'))
    }
    return Promise.resolve(state.sourceJob)
  },
  cancelDesktopSourceValidation: (id: string) => {
    if (state.sourceCancelError) return Promise.reject(state.sourceCancelError)
    if (!state.sourceJob || state.sourceJob.id !== id) {
      return Promise.reject(new Error('source job was not found'))
    }
    state.sourceJob = {
      ...state.sourceJob,
      status: 'cancelling',
      summary: 'Cancelling source validation…',
    }
    return Promise.resolve(state.sourceJob)
  },
}
// The framework update adapter calls the desktop_update_* services by name.
const updateServices: Record<string, (args?: Record<string, unknown>) => Promise<unknown>> = {
  desktop_update_status: () => apiMock.getDesktopUpdate(),
  desktop_update_check: () => apiMock.checkDesktopUpdate(),
  desktop_update_install: (args) =>
    apiMock.installDesktopUpdate(String(args?.['expectedVersion']), args?.['restart'] === true),
  desktop_update_cancel: () => apiMock.cancelDesktopUpdate(),
}
// Settings reaches the desktop through both API modules; one double serves them.
const realSettingsApi = await import('../api/settingsApi')
const apiDouble = {
  ...realSettingsApi,
  ...apiMock,
  invokeDesktopUpdate: (command: string, args?: Record<string, unknown>) => {
    const service = updateServices[command]
    return service ? service(args) : Promise.reject(new Error(`unexpected ${command}`))
  },
}
mock.module('../api/api', () => apiDouble)
mock.module('../api/settingsApi', () => apiDouble)
export const { App, ServiceHealthIndicator } = await import('../App')
export const { SettingsView } = await import('../components/SettingsView')
export async function flushDesktopBootstrap() {
  // The shell starts several independent control-plane reads on mount. Keep
  // those promise continuations inside React's act scope before asserting or
  // dispatching the first user event.
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0))
    await Promise.resolve()
    await Promise.resolve()
    await Promise.resolve()
  })
}
// The rail footer keeps a single utilities trigger, so every destination behind
// it is reached through the menu. The trigger opens on pointerdown and an item
// selects on click.
export function utilitiesTrigger() {
  return screen.getByRole('button', {
    name: 'User settings',
  })
}
export async function openSidebarDestination(label: string) {
  const trigger = screen.queryByRole('button', { name: 'User settings' })
  if (!trigger) {
    fireEvent.click(screen.getByRole('button', { name: label }))
    return
  }
  fireEvent.pointerDown(trigger)
  const item = await screen.findByRole('menuitem', {
    name: label === 'Settings' ? /^Settings\b/ : label,
  })
  fireEvent.click(item)
  const menu = item.closest('[role="menu"]')
  if (menu) {
    // The menu closes before the destination takes over; with no exit
    // animation running (see harness.ts), it leaves the page at once.
    await waitFor(() => expect(menu.isConnected).toBe(false))
  }
}
export async function openUpdaterFromMenu() {
  await openSidebarDestination('Updates')
  return screen.findByRole('dialog', { name: /Version & updates/i })
}
export async function installUpdateFromDialog() {
  const install = await screen.findByRole('button', { name: 'Install and restart' })
  await waitFor(() => expect(isActionDisabled(install as HTMLButtonElement)).toBe(false))
  fireEvent.click(install)
}
// The shared confirmation is modal, so the rest of the page is aria-hidden while
// it is open. These helpers reach that page the way a background task or a
// global shortcut does: programmatically, without going through the dialog.
export async function editSettingsDraftBehindConfirmation() {
  fireEvent.keyDown(window, { key: ',', metaKey: true })
  // The first visit loads the lazy Settings chunk, which can outlast the
  // default wait.
  await screen.findByRole(
    'heading',
    { level: 1, name: 'Settings', hidden: true },
    { timeout: 5000 }
  )
  fireEvent.click(screen.getByRole('tab', { name: 'Workspaces', hidden: true }))
  fireEvent.input((await screen.findAllByLabelText('Display name', {}, { timeout: 5000 }))[0], {
    target: { value: 'Draft work' },
  })
}
export async function saveSettingsBehindConfirmation(reloaded: DesktopSettings) {
  const calls = state.saveSettingsCalls
  state.settings = reloaded
  fireEvent.click(screen.getByRole('button', { name: 'Save changes', hidden: true }))
  await waitFor(() => expect(state.saveSettingsCalls).toBe(calls + 1))
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 20))
  })
}
export async function continueConfirmation() {
  fireEvent.click(
    within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Continue' })
  )
  await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
}

export function openSystemStatus() {
  const trigger = screen.queryByRole('button', { name: 'System status' })
  if (trigger && trigger.getAttribute('aria-expanded') !== 'true') fireEvent.click(trigger)
}
export function getSystemAction(options: { name: string | RegExp }) {
  openSystemStatus()
  return screen.getByRole('button', options)
}
export function findSystemAction(options: { name: string | RegExp }) {
  openSystemStatus()
  return screen.findByRole('button', options)
}
