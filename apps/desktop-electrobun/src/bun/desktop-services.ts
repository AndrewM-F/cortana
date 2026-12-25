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
  'brain_runtime_status',
  'brain_managed_principals',
  'brain_edit_managed_principal',
  'brain_answer',
  'brain_context',
  'brain_reflect',
  'brain_memory_candidates',
  'brain_memory_candidate_action',
  'brain_memory_consolidation_control',
  'brain_memory_derived',
  'brain_memory_export',
  'brain_memory_forget',
  'brain_documents',
  'brain_document',
  'brain_document_chunks',
  'brain_graph',
  'brain_audit',
  'desktop_audit',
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
  'desktop_runtime_bootstrap_plan',
  'desktop_runtime_bootstrap_install',
  'desktop_native_runtime_plan',
  'desktop_native_runtime_install',
  'desktop_native_runtime_status',
  'desktop_native_runtime_uninstall_plan',
  'desktop_native_runtime_uninstall',
  'desktop_hardware_probe',
  'desktop_model_setup_plan',
  'desktop_model_activation_plan',
  'desktop_model_activate',
  'desktop_model_license_accept',
  'desktop_model_license_status',
  'desktop_model_verify',
  'desktop_model_download',
  'desktop_runtime_environment_list',
  'desktop_runtime_environment_plan',
  'desktop_runtime_environment_install',
  'desktop_runtime_environment_uninstall_plan',
  'desktop_runtime_environment_uninstall',
  'desktop_installer_status',
  'desktop_installer_cancel',
  'desktop_source_validation_start',
  'desktop_source_remove',
  'desktop_source_connection_check_start',
  'desktop_source_authorization_start',
  'desktop_source_trial_sync_start',
  'desktop_source_emptied_remove_start',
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
 * each run: five minutes per `service` command, and an install or action
 * runs its command(s) and then a status report (one more `service` run); a
 * whole-app action runs one command per core service (at most two) plus that
 * report. A readiness scan probes tool versions (15 seconds each, Python's
 * candidates together, then uv's interpreter: 45 seconds at most) before the
 * 330-second readiness report; an embedding migration runs for up to 90
 * seconds. The host waits a minute longer than the sum, so its own timeout
 * only catches a hung bridge. Other calls use the bridge's default.
 */
const SERVICE_RUN_MS = 5 * MINUTE
export const BRIDGE_CALL_TIMEOUT_MS: Readonly<Partial<Record<string, number>>> = {
  desktop_hardware_probe: 20_000,
  desktop_model_setup_plan: 25_000,
  desktop_model_activation_plan: 65_000,
  desktop_model_activate: 65_000,
  desktop_model_license_accept: 40_000,
  desktop_model_license_status: 15_000,
  desktop_runtime_environment_list: 20_000,
  desktop_runtime_environment_plan: 45_000,
  desktop_runtime_environment_install: 45_000,
  desktop_runtime_environment_uninstall_plan: 20_000,
  desktop_runtime_environment_uninstall: 20_000,
  desktop_services_status: SERVICE_RUN_MS + MINUTE,
  desktop_services_install: 2 * SERVICE_RUN_MS + MINUTE,
  desktop_services_install_sync: 2 * SERVICE_RUN_MS + MINUTE,
  desktop_service_action: 2 * SERVICE_RUN_MS + MINUTE,
  desktop_services_action_all: 3 * SERVICE_RUN_MS + MINUTE,
  desktop_readiness_scan: 15_000 + 45_000 + 330_000 + MINUTE,
  desktop_embedding_generation_migrate: 90_000 + MINUTE,
  desktop_source_remove: 120_000 + MINUTE,
}

/** The bridge's own request line limit (`MAX_REQUEST_BYTES` in bridge.rs). */
const BRIDGE_MAX_REQUEST_BYTES = 1024 * 1024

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
