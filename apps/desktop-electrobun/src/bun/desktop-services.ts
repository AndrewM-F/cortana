import type { createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import type { BridgeReply } from './bridge'

/**
 * Tauri command names the Electrobun shell serves through the Rust bridge.
 * Keep in step with `COMMANDS` in apps/desktop/core/src/bridge.rs; each
 * migrated command group is added to both lists.
 */
export const BRIDGE_COMMANDS = [
  'desktop_info',
  'desktop_settings_get',
  'desktop_settings_save',
] as const

const MAX_ARGUMENT_KEYS = 32

/** Accept the renderer's `invokeDesktop` arguments: absent, null, or a plain object. */
export function parseCommandArgs(value: unknown): Record<string, unknown> {
  if (value === undefined || value === null) return {}
  if (typeof value !== 'object' || Array.isArray(value)) throw new Error('Invalid input')
  if (Object.getPrototypeOf(value) !== Object.prototype && Object.getPrototypeOf(value) !== null)
    throw new Error('Invalid input')
  if (Object.keys(value).length > MAX_ARGUMENT_KEYS) throw new Error('Invalid input')
  return value as Record<string, unknown>
}

/**
 * Register each bridge command as a framework service of the same name. The
 * service value is the bridge's `{ok, value | error}` reply: the framework
 * registry reduces a thrown error to a bare `service_failed` code, so command
 * errors travel as data to keep the readable message the Tauri shell shows.
 */
export function registerBridgeServices<Principal>(options: {
  services: ReturnType<typeof createServiceRegistry<Principal>>
  bridge: { request(command: string, args: Record<string, unknown>): Promise<BridgeReply> }
  authorize(principal: Principal): boolean
  commands?: readonly string[]
}): () => void {
  const unregister = (options.commands ?? BRIDGE_COMMANDS).map((command) =>
    options.services.register(command, {
      parse: parseCommandArgs,
      authorize: (principal) => options.authorize(principal),
      run: (_principal, args) => options.bridge.request(command, args),
    })
  )
  return () => {
    for (const remove of unregister) remove()
  }
}
