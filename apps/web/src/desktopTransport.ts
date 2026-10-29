import type { ServiceResult } from '@adea-ai/app-framework/service-registry'
import { invoke, isTauri } from '@tauri-apps/api/core'

/**
 * The desktop shell hosting this renderer, if any. The Tauri shell exposes
 * `isTauri`; the Electrobun shell's framework preload defines
 * `__frameworkAcquireBootstrap` before any page script runs.
 */
export type DesktopShell = 'tauri' | 'electrobun' | null

const FRAMEWORK_BOOTSTRAP = '__frameworkAcquireBootstrap'

export function detectDesktopShell(
  scope: object = globalThis,
  tauri: () => boolean = isTauri
): DesktopShell {
  if (tauri()) return 'tauri'
  if (typeof Reflect.get(scope, FRAMEWORK_BOOTSTRAP) === 'function') return 'electrobun'
  return null
}

/** The part of the framework desktop client this transport uses. */
export type FrameworkServiceClient = {
  invoke(name: string, input: unknown): Promise<ServiceResult>
}

const frameworkFailures: Record<string, string> = {
  unknown_service: 'is not available in this Cortana Desktop build yet',
  invalid_input: 'received invalid arguments',
  unauthorized: 'is not allowed from this window',
  service_failed: 'failed',
}

/**
 * Route `invokeDesktop(command, args)` to the hosting shell: Tauri IPC in the
 * Tauri shell, a framework service of the same name in the Electrobun shell.
 * The framework client loads lazily so the Tauri and browser bundles never
 * fetch it.
 */
export function createDesktopInvoker(options: {
  shell: DesktopShell
  tauriInvoke?: <T>(command: string, args?: Record<string, unknown>) => Promise<T>
  connectFramework?: () => Promise<FrameworkServiceClient>
}) {
  const tauriInvoke = options.tauriInvoke ?? invoke
  const connectFramework =
    options.connectFramework ??
    (async () => (await import('@adea-ai/app-framework/desktop-client')).createDesktopClient())
  let framework: Promise<FrameworkServiceClient> | undefined
  return async function invokeDesktopCommand<T>(
    command: string,
    args?: Record<string, unknown>
  ): Promise<T> {
    if (options.shell === 'tauri') return tauriInvoke<T>(command, args)
    if (options.shell !== 'electrobun') throw new Error('Desktop commands require Cortana Desktop')
    framework ??= connectFramework().catch((error: unknown) => {
      framework = undefined
      throw error
    })
    const result = await (await framework).invoke(command, args ?? {})
    if (result.ok) return result.value as T
    // A bridge error keeps the readable message the Tauri shell rejects with.
    if (result.code === 'service_error') throw new Error(result.error.message)
    throw new Error(`Desktop command ${command} ${frameworkFailures[result.code] ?? 'failed'}`)
  }
}
