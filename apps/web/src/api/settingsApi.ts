//! The desktop calls only Settings makes: source setup and discovery, services,
//! schedules, backups, audit and exports. They load with Settings instead of the
//! startup chunk; the calls the shell itself makes stay in api.ts.

import {
  invokeDesktop,
  invokeDesktopInstallerJob,
  invokeDesktopSourceJob,
  isDesktopApp,
} from './api'
import {
  parseAuditEvents,
  parseDesktopSchedule,
  parseDesktopServiceReport,
  parseDesktopVaultExport,
} from './responseParsers'
import type {
  AuditEvent,
  BuzzCommunityList,
  DesktopDatabaseActionResult,
  DesktopInfo,
  DesktopInitialSyncOutcome,
  DesktopInitialSyncPlan,
  DesktopInstallJob,
  DesktopSchedule,
  DesktopSecretStorageMigration,
  DesktopServiceReport,
  DesktopSettingsExport,
  DesktopSettingsImport,
  DesktopSourceJob,
  DesktopVaultExport,
  DiscordChannelList,
  DiscordServerList,
  GithubRepositoryList,
  InitialSyncBudget,
  ProviderModelKind,
  ProviderModelList,
  SlackWorkspaceList,
} from '../types'

export type ManagedPrincipal = {
  principal: string
  scopes: string[]
  acl: string[]
  active: boolean
}

export type ManagedPrincipalEdit =
  | { action: 'mint'; principal: string; scopes: string[]; acl: string[] }
  | { action: 'rotate' | 'revoke'; principal: string }

export function getManagedPrincipals(): Promise<ManagedPrincipal[]> {
  return invokeDesktop('brain_managed_principals')
}

export function editManagedPrincipal(
  request: ManagedPrincipalEdit
): Promise<ManagedPrincipal & { token?: string }> {
  return invokeDesktop('brain_edit_managed_principal', { request, approved: true })
}

export async function removeDesktopSource(
  source: string,
  plan: boolean,
  expectedFingerprint?: string
): Promise<{
  documents?: number
  chunks?: number
  deleted_documents?: number
  configuration_fingerprint?: string
  source?: string
  project?: string
}> {
  if (!isDesktopApp) throw new Error('Source purge is available in Cortana Desktop')
  return invokeDesktop('desktop_source_remove', {
    source,
    plan,
    approved: !plan,
    ...(expectedFingerprint ? { expectedFingerprint } : {}),
  })
}

export async function migrateDesktopSecrets(): Promise<DesktopSecretStorageMigration> {
  if (!isDesktopApp) throw new Error('Secure-storage migration is available in Cortana Desktop')
  return invokeDesktop<DesktopSecretStorageMigration>('desktop_secret_storage_migrate', {
    approved: true,
  })
}

export async function exportDesktopSettings(): Promise<DesktopSettingsExport | null> {
  if (!isDesktopApp) throw new Error('Settings export is available in Cortana Desktop')
  return invokeDesktop<DesktopSettingsExport | null>('desktop_settings_export')
}

export async function importDesktopSettings(): Promise<DesktopSettingsImport | null> {
  if (!isDesktopApp) throw new Error('Settings import is available in Cortana Desktop')
  return invokeDesktop<DesktopSettingsImport | null>('desktop_settings_import')
}

export async function startDesktopVaultExport(
  workspaces: string[],
  dryRun: boolean
): Promise<DesktopVaultExport | null> {
  if (!isDesktopApp) throw new Error('Vault export is available in Cortana Desktop')
  return invokeDesktop<DesktopVaultExport | null>('desktop_vault_export_start', {
    workspaces,
    dryRun,
    approved: !dryRun,
  })
}

async function invokeDesktopVaultExport(
  command: string,
  args?: Record<string, unknown>
): Promise<DesktopVaultExport> {
  return parseDesktopVaultExport(await invokeDesktop<DesktopVaultExport>(command, args))
}

export async function getDesktopVaultExport(id: string): Promise<DesktopVaultExport> {
  if (!isDesktopApp) throw new Error('Vault export is available in Cortana Desktop')
  return invokeDesktopVaultExport('desktop_vault_export_status', { id })
}

export async function cancelDesktopVaultExport(id: string): Promise<DesktopVaultExport> {
  if (!isDesktopApp) throw new Error('Vault export is available in Cortana Desktop')
  return invokeDesktopVaultExport('desktop_vault_export_cancel', { id })
}

export async function migrateDesktopEmbeddingGeneration(from: string): Promise<string> {
  if (!isDesktopApp)
    throw new Error('Embedding generation migration is available in Cortana Desktop')
  return invokeDesktop<string>('desktop_embedding_generation_migrate', { from, approved: true })
}

export async function setDesktopAutostart(enabled: boolean): Promise<DesktopInfo> {
  if (!isDesktopApp) throw new Error('Desktop autostart is available in Cortana Desktop')
  return invokeDesktop<DesktopInfo>('desktop_autostart_set', { enabled })
}

export async function installDesktopServices(): Promise<DesktopServiceReport> {
  if (!isDesktopApp) throw new Error('Service installation is available in Cortana Desktop')
  return parseDesktopServiceReport(
    await invokeDesktop<DesktopServiceReport>('desktop_services_install', { approved: true })
  )
}

export async function installDesktopSyncService(): Promise<DesktopServiceReport> {
  if (!isDesktopApp) throw new Error('Recurring sync installation is available in Cortana Desktop')
  return parseDesktopServiceReport(
    await invokeDesktop<DesktopServiceReport>('desktop_services_install_sync', { approved: true })
  )
}

export async function getDesktopSchedule(): Promise<DesktopSchedule> {
  if (!isDesktopApp) throw new Error('Service scheduling is available in Cortana Desktop')
  return parseDesktopSchedule(await invokeDesktop<DesktopSchedule>('desktop_schedule_get'))
}

export async function saveDesktopSchedule(schedule: DesktopSchedule): Promise<DesktopSchedule> {
  if (!isDesktopApp) throw new Error('Service scheduling is available in Cortana Desktop')
  return parseDesktopSchedule(
    await invokeDesktop<DesktopSchedule>('desktop_schedule_save', { schedule })
  )
}

export async function runDesktopServiceAction(
  service: DesktopServiceReport['services'][number]['name'],
  action: 'start' | 'stop' | 'restart'
): Promise<DesktopServiceReport> {
  if (!isDesktopApp) throw new Error('Service control is available in Cortana Desktop')
  return parseDesktopServiceReport(
    await invokeDesktop<DesktopServiceReport>('desktop_service_action', {
      service,
      action,
      approved: true,
    })
  )
}

export async function backupDesktopDatabase(): Promise<DesktopDatabaseActionResult | null> {
  if (!isDesktopApp) throw new Error('Database backup is available in Cortana Desktop')
  return invokeDesktop<DesktopDatabaseActionResult | null>('desktop_database_backup', {
    approved: true,
  })
}

export async function restoreDesktopDatabase(): Promise<DesktopDatabaseActionResult | null> {
  if (!isDesktopApp) throw new Error('Database restore is available in Cortana Desktop')
  return invokeDesktop<DesktopDatabaseActionResult | null>('desktop_database_restore', {
    approved: true,
  })
}

export async function getRuntimeAudit(limit = 100): Promise<AuditEvent[]> {
  if (!isDesktopApp) throw new Error('Audit is available in Cortana Desktop')
  return parseAuditEvents(await invokeDesktop<AuditEvent[]>('brain_audit', { limit }))
}

export async function getDesktopAudit(limit = 100): Promise<AuditEvent[]> {
  if (!isDesktopApp) throw new Error('Audit is available in Cortana Desktop')
  return parseAuditEvents(await invokeDesktop<AuditEvent[]>('desktop_audit', { limit }))
}

export async function openDesktopSecretFile(): Promise<void> {
  if (!isDesktopApp) throw new Error('Secret file opens are available in Cortana Desktop')
  return invokeDesktop<void>('desktop_secret_file_open')
}

export async function startDesktopInstaller(tool: string): Promise<DesktopInstallJob> {
  if (!isDesktopApp) throw new Error('Installer is available in Cortana Desktop')
  return invokeDesktopInstallerJob('desktop_installer_start', { tool, approved: true })
}

export async function cancelDesktopInstaller(id: string): Promise<DesktopInstallJob> {
  if (!isDesktopApp) throw new Error('Installer is available in Cortana Desktop')
  return invokeDesktopInstallerJob('desktop_installer_cancel', { id })
}

export async function startDesktopSourceValidation(
  source: string,
  budget?: InitialSyncBudget
): Promise<DesktopSourceJob> {
  if (!isDesktopApp) throw new Error('Source validation is available in Cortana Desktop')
  return invokeDesktopSourceJob(
    'desktop_source_validation_start',
    budget ? { source, budget } : { source }
  )
}

export async function startDesktopSourceConnectionCheck(source: string): Promise<DesktopSourceJob> {
  if (!isDesktopApp) throw new Error('Source connection checks are available in Cortana Desktop')
  return invokeDesktopSourceJob('desktop_source_connection_check_start', { source })
}

export async function startDesktopSourceTrialSync(source: string): Promise<DesktopSourceJob> {
  if (!isDesktopApp) throw new Error('Trial sync is available in Cortana Desktop')
  return invokeDesktopSourceJob('desktop_source_trial_sync_start', {
    source,
    approved: true,
  })
}

export async function listDesktopGithubRepositories(source: string): Promise<GithubRepositoryList> {
  if (!isDesktopApp) throw new Error('GitHub repository discovery is available in Cortana Desktop')
  return invokeDesktop<GithubRepositoryList>('desktop_github_repositories', { source })
}

export async function listDesktopDiscordChannels(source: string): Promise<DiscordChannelList> {
  if (!isDesktopApp) throw new Error('Discord channel discovery is available in Cortana Desktop')
  return invokeDesktop<DiscordChannelList>('desktop_discord_channels', { source })
}

export async function listDesktopDiscordServers(source: string): Promise<DiscordServerList> {
  if (!isDesktopApp) throw new Error('Discord server discovery is available in Cortana Desktop')
  return invokeDesktop<DiscordServerList>('desktop_discord_servers', { source })
}

export async function listDesktopSlackWorkspaces(source: string): Promise<SlackWorkspaceList> {
  if (!isDesktopApp) throw new Error('Slack workspace discovery is available in Cortana Desktop')
  return invokeDesktop<SlackWorkspaceList>('desktop_slack_workspaces', { source })
}

export async function listDesktopBuzzCommunities(source: string): Promise<BuzzCommunityList> {
  if (!isDesktopApp) throw new Error('Buzz community discovery is available in Cortana Desktop')
  return invokeDesktop<BuzzCommunityList>('desktop_buzz_communities', { source })
}

export async function listDesktopProviderModels(
  kind: ProviderModelKind
): Promise<ProviderModelList> {
  if (!isDesktopApp) throw new Error('Provider model discovery is available in Cortana Desktop')
  return invokeDesktop<ProviderModelList>('desktop_provider_models', { kind })
}

export async function pickDesktopPath(
  kind:
    | 'directory'
    | 'source-file'
    | 'oauth-client'
    | 'google-token'
    | 'github-token'
    | 'discord-token'
    | 'slack-token'
): Promise<string | null> {
  if (!isDesktopApp) throw new Error('Native path selection is available in Cortana Desktop')
  return invokeDesktop<string | null>('desktop_path_pick', { kind })
}

export async function planDesktopInitialSync(
  source: string,
  budget: InitialSyncBudget
): Promise<DesktopInitialSyncPlan> {
  if (!isDesktopApp) throw new Error('Initial sync is available in Cortana Desktop')
  const outcome = await invokeDesktop<DesktopInitialSyncOutcome>('desktop_source_initial_sync', {
    source,
    budget,
    operation: 'plan',
    planId: '',
    approved: false,
  })
  if (outcome.outcome !== 'plan') {
    throw new Error('Initial sync plan request returned an unexpected result')
  }
  return outcome
}

export async function startDesktopInitialSync(
  source: string,
  budget: InitialSyncBudget,
  planId: string
): Promise<DesktopSourceJob> {
  if (!isDesktopApp) throw new Error('Initial sync is available in Cortana Desktop')
  const outcome = await invokeDesktop<DesktopInitialSyncOutcome>('desktop_source_initial_sync', {
    source,
    budget,
    operation: 'execute',
    planId,
    approved: true,
  })
  if (outcome.outcome !== 'job') {
    throw new Error('Initial sync execution returned an unexpected result')
  }
  return outcome
}
