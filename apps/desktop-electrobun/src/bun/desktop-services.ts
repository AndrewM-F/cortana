import type { createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import { registerSidecarServices } from '@adea-ai/app-framework/sidecar-services'
import type { Sidecar } from '@adea-ai/app-framework/sidecar'

/**
 * Desktop command names the Electrobun shell serves through the Rust bridge.
 * Keep in step with `COMMANDS` in apps/desktop/core/src/bridge.rs; each
 * migrated command group is added to both lists.
 */
export const BRIDGE_COMMANDS = [
  'desktop_info',
  'desktop_settings_get',
  'desktop_settings_save',
  'brain_status',
  'brain_answer',
  'brain_context',
  'brain_reflect',
  'brain_memory_candidates',
  'brain_memory_candidate_action',
  'brain_memory_consolidation_control',
  'brain_memory_derived',
  'brain_memory_export',
  'brain_documents',
  'brain_document',
  'brain_graph',
  'brain_audit',
  'desktop_audit',
  'desktop_project_open',
  'desktop_secret_file_open',
  'desktop_url_open',
  'desktop_schedule_get',
  'desktop_schedule_save',
  'desktop_secret_storage_migrate',
  'desktop_services_status',
  'desktop_services_install',
  'desktop_services_install_sync',
  'desktop_service_action',
  'desktop_services_action_all',
  'desktop_autostart_set',
  'desktop_vault_export_status',
  'desktop_vault_export_cancel',
  'desktop_installer_start',
  'desktop_installer_status',
  'desktop_installer_cancel',
  'desktop_source_validation_start',
  'desktop_source_connection_check_start',
  'desktop_source_authorization_start',
  'desktop_source_trial_sync_start',
  'desktop_source_setup_open',
  'desktop_github_repositories',
  'desktop_discord_channels',
  'desktop_discord_servers',
  'desktop_slack_workspaces',
  'desktop_buzz_communities',
  'desktop_source_initial_sync',
  'desktop_source_validation_status',
  'desktop_source_jobs_status',
  'desktop_source_validation_cancel',
  'desktop_readiness_scan',
  'desktop_embedding_generation_migrate',
  'desktop_provider_models',
] as const

const MINUTE = 60_000

/**
 * Commands that run the bundled `cortana` runtime for minutes. Rust bounds
 * each run (five minutes per service command, one per core service for a
 * whole-app action, 330 seconds for the readiness report, 90 for an
 * embedding migration), so the host waits a minute longer than that bound
 * and its own timeout only catches a hung bridge. Other calls use the
 * bridge's default.
 */
export const BRIDGE_CALL_TIMEOUT_MS: Readonly<Partial<Record<string, number>>> = {
  desktop_services_status: 6 * MINUTE,
  desktop_services_install: 6 * MINUTE,
  desktop_services_install_sync: 6 * MINUTE,
  desktop_service_action: 6 * MINUTE,
  desktop_services_action_all: 11 * MINUTE,
  desktop_readiness_scan: 330_000 + MINUTE,
  desktop_embedding_generation_migrate: 90_000 + MINUTE,
}

/** The bridge's own request line limit (`MAX_REQUEST_BYTES` in bridge.rs). */
export const BRIDGE_MAX_REQUEST_BYTES = 1024 * 1024

/**
 * Register each bridge command as a framework service of the same name, so
 * `invokeDesktop(command, args)` reaches it unchanged. A Rust error arrives in
 * the renderer as a `service_error` carrying the bridge's readable message.
 */
export function registerBridgeServices<Principal>(options: {
  services: ReturnType<typeof createServiceRegistry<Principal>>
  bridge: Pick<Sidecar, 'call'>
  authorize(principal: Principal): boolean
}): () => void {
  return registerSidecarServices({
    services: options.services,
    sidecar: {
      call: (command, args) =>
        options.bridge.call(command, args, { timeoutMs: BRIDGE_CALL_TIMEOUT_MS[command] }),
    },
    commands: BRIDGE_COMMANDS,
    authorize: (principal) => options.authorize(principal),
    maxBodyBytes: BRIDGE_MAX_REQUEST_BYTES,
  })
}
