import type { createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import { registerSidecarServices } from '@adea-ai/app-framework/sidecar-services'
import type { Sidecar } from '@adea-ai/app-framework/sidecar'

/**
 * Tauri command names the Electrobun shell serves through the Rust bridge.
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
] as const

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
    sidecar: options.bridge,
    commands: BRIDGE_COMMANDS,
    authorize: (principal) => options.authorize(principal),
    maxBodyBytes: BRIDGE_MAX_REQUEST_BYTES,
  })
}
