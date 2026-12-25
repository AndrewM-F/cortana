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
import { requireDesktop } from './requireDesktop'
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
  requireDesktop(isDesktopApp, 'Source purge is')
  return invokeDesktop('desktop_source_remove', {
    source,
    plan,
    approved: !plan,
    ...(expectedFingerprint ? { expectedFingerprint } : {}),
  })
}

export async function migrateDesktopSecrets(): Promise<DesktopSecretStorageMigration> {
  requireDesktop(isDesktopApp, 'Secure-storage migration is')
  return invokeDesktop<DesktopSecretStorageMigration>('desktop_secret_storage_migrate', {
    approved: true,
  })
}

export async function exportDesktopSettings(): Promise<DesktopSettingsExport | null> {
  requireDesktop(isDesktopApp, 'Settings export is')
  return invokeDesktop<DesktopSettingsExport | null>('desktop_settings_export')
}

export async function importDesktopSettings(): Promise<DesktopSettingsImport | null> {
  requireDesktop(isDesktopApp, 'Settings import is')
  return invokeDesktop<DesktopSettingsImport | null>('desktop_settings_import')
}

export async function startDesktopVaultExport(
  workspaces: string[],
  dryRun: boolean
): Promise<DesktopVaultExport | null> {
  requireDesktop(isDesktopApp, 'Vault export is')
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
  requireDesktop(isDesktopApp, 'Vault export is')
  return invokeDesktopVaultExport('desktop_vault_export_status', { id })
}

export async function cancelDesktopVaultExport(id: string): Promise<DesktopVaultExport> {
  requireDesktop(isDesktopApp, 'Vault export is')
  return invokeDesktopVaultExport('desktop_vault_export_cancel', { id })
}

export async function migrateDesktopEmbeddingGeneration(from: string): Promise<string> {
  requireDesktop(isDesktopApp, 'Embedding generation migration is')
  return invokeDesktop<string>('desktop_embedding_generation_migrate', { from, approved: true })
}

export async function setDesktopAutostart(enabled: boolean): Promise<DesktopInfo> {
  requireDesktop(isDesktopApp, 'Desktop autostart is')
  return invokeDesktop<DesktopInfo>('desktop_autostart_set', { enabled })
}

export async function installDesktopServices(): Promise<DesktopServiceReport> {
  requireDesktop(isDesktopApp, 'Service installation is')
  return parseDesktopServiceReport(
    await invokeDesktop<DesktopServiceReport>('desktop_services_install', { approved: true })
  )
}

export async function installDesktopSyncService(): Promise<DesktopServiceReport> {
  requireDesktop(isDesktopApp, 'Recurring sync installation is')
  return parseDesktopServiceReport(
    await invokeDesktop<DesktopServiceReport>('desktop_services_install_sync', { approved: true })
  )
}

export async function getDesktopSchedule(): Promise<DesktopSchedule> {
  requireDesktop(isDesktopApp, 'Service scheduling is')
  return parseDesktopSchedule(await invokeDesktop<DesktopSchedule>('desktop_schedule_get'))
}

export async function saveDesktopSchedule(schedule: DesktopSchedule): Promise<DesktopSchedule> {
  requireDesktop(isDesktopApp, 'Service scheduling is')
  return parseDesktopSchedule(
    await invokeDesktop<DesktopSchedule>('desktop_schedule_save', { schedule })
  )
}

export async function runDesktopServiceAction(
  service: DesktopServiceReport['services'][number]['name'],
  action: 'start' | 'stop' | 'restart'
): Promise<DesktopServiceReport> {
  requireDesktop(isDesktopApp, 'Service control is')
  return parseDesktopServiceReport(
    await invokeDesktop<DesktopServiceReport>('desktop_service_action', {
      service,
      action,
      approved: true,
    })
  )
}

export async function backupDesktopDatabase(): Promise<DesktopDatabaseActionResult | null> {
  requireDesktop(isDesktopApp, 'Database backup is')
  return invokeDesktop<DesktopDatabaseActionResult | null>('desktop_database_backup', {
    approved: true,
  })
}

export async function restoreDesktopDatabase(): Promise<DesktopDatabaseActionResult | null> {
  requireDesktop(isDesktopApp, 'Database restore is')
  return invokeDesktop<DesktopDatabaseActionResult | null>('desktop_database_restore', {
    approved: true,
  })
}

export async function getRuntimeAudit(limit = 100): Promise<AuditEvent[]> {
  requireDesktop(isDesktopApp, 'Audit is')
  return parseAuditEvents(await invokeDesktop<AuditEvent[]>('brain_audit', { limit }))
}

export async function getDesktopAudit(limit = 100): Promise<AuditEvent[]> {
  requireDesktop(isDesktopApp, 'Audit is')
  return parseAuditEvents(await invokeDesktop<AuditEvent[]>('desktop_audit', { limit }))
}

export async function openDesktopSecretFile(): Promise<void> {
  requireDesktop(isDesktopApp, 'Secret file opens are')
  return invokeDesktop<void>('desktop_secret_file_open')
}

export async function startDesktopInstaller(tool: string): Promise<DesktopInstallJob> {
  requireDesktop(isDesktopApp, 'Installer is')
  return invokeDesktopInstallerJob('desktop_installer_start', { tool, approved: true })
}

export async function cancelDesktopInstaller(id: string): Promise<DesktopInstallJob> {
  requireDesktop(isDesktopApp, 'Installer is')
  return invokeDesktopInstallerJob('desktop_installer_cancel', { id })
}

export async function startDesktopSourceValidation(
  source: string,
  budget?: InitialSyncBudget
): Promise<DesktopSourceJob> {
  requireDesktop(isDesktopApp, 'Source validation is')
  return invokeDesktopSourceJob(
    'desktop_source_validation_start',
    budget ? { source, budget } : { source }
  )
}

export async function startDesktopSourceConnectionCheck(source: string): Promise<DesktopSourceJob> {
  requireDesktop(isDesktopApp, 'Source connection checks are')
  return invokeDesktopSourceJob('desktop_source_connection_check_start', { source })
}

export async function startDesktopSourceTrialSync(source: string): Promise<DesktopSourceJob> {
  requireDesktop(isDesktopApp, 'Trial sync is')
  return invokeDesktopSourceJob('desktop_source_trial_sync_start', {
    source,
    approved: true,
  })
}

export async function listDesktopGithubRepositories(source: string): Promise<GithubRepositoryList> {
  requireDesktop(isDesktopApp, 'GitHub repository discovery is')
  return invokeDesktop<GithubRepositoryList>('desktop_github_repositories', { source })
}

export async function listDesktopDiscordChannels(source: string): Promise<DiscordChannelList> {
  requireDesktop(isDesktopApp, 'Discord channel discovery is')
  return invokeDesktop<DiscordChannelList>('desktop_discord_channels', { source })
}

export async function listDesktopDiscordServers(source: string): Promise<DiscordServerList> {
  requireDesktop(isDesktopApp, 'Discord server discovery is')
  return invokeDesktop<DiscordServerList>('desktop_discord_servers', { source })
}

export async function listDesktopSlackWorkspaces(source: string): Promise<SlackWorkspaceList> {
  requireDesktop(isDesktopApp, 'Slack workspace discovery is')
  return invokeDesktop<SlackWorkspaceList>('desktop_slack_workspaces', { source })
}

export async function listDesktopBuzzCommunities(source: string): Promise<BuzzCommunityList> {
  requireDesktop(isDesktopApp, 'Buzz community discovery is')
  return invokeDesktop<BuzzCommunityList>('desktop_buzz_communities', { source })
}

export async function listDesktopProviderModels(
  kind: ProviderModelKind
): Promise<ProviderModelList> {
  requireDesktop(isDesktopApp, 'Provider model discovery is')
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
  requireDesktop(isDesktopApp, 'Native path selection is')
  return invokeDesktop<string | null>('desktop_path_pick', { kind })
}

export async function planDesktopInitialSync(
  source: string,
  budget: InitialSyncBudget
): Promise<DesktopInitialSyncPlan> {
  requireDesktop(isDesktopApp, 'Initial sync is')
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
  requireDesktop(isDesktopApp, 'Initial sync is')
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
