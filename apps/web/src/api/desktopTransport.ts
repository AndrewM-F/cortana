import type { ServiceResult } from '@adea-ai/app-framework/service-registry'

/**
 * The desktop shell hosting this renderer, if any. The Electrobun shell's
 * framework preload defines `__frameworkAcquireBootstrap` before any page
 * script runs.
 */
export type DesktopShell = 'electrobun' | null

const FRAMEWORK_BOOTSTRAP = '__frameworkAcquireBootstrap'

export function detectDesktopShell(scope: object = globalThis): DesktopShell {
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

/** What the shell's window preload throws once its host refuses this window a new session. */
const WINDOW_GRANT_ENDED = 'Window bootstrap unavailable'

/**
 * The host grants a window sessions for 12 hours. After that no call or reload can reconnect it,
 * only a new window, so say that instead of the framework's internal message.
 */
function withReopenHint(client: FrameworkServiceClient): FrameworkServiceClient {
  return {
    invoke: (name, input) =>
      client.invoke(name, input).catch((error: unknown) => {
        if (error instanceof Error && error.message === WINDOW_GRANT_ENDED)
          throw new Error(
            'This window lost its connection to Cortana Desktop. Quit and reopen Cortana to continue.',
            { cause: error }
          )
        throw error
      }),
  }
}

/**
 * One lazily loaded framework desktop client shared by every caller in this renderer (the
 * desktop commands and the voice client); a failed connection is retried on the next call.
 * The framework client loads lazily so the browser bundle never fetches it.
 */
function sharedFrameworkConnection(
  connect: () => Promise<FrameworkServiceClient> = async () =>
    (await import('@adea-ai/app-framework/desktop-client')).createDesktopClient()
): () => Promise<FrameworkServiceClient> {
  let framework: Promise<FrameworkServiceClient> | undefined
  return () =>
    (framework ??= connect().then(withReopenHint, (error: unknown) => {
      framework = undefined
      throw error
    }))
}

/**
 * This renderer's framework desktop client. Each window bootstrap revokes the previous session,
 * so the desktop commands and the voice client must share this one connection.
 */
export const connectDesktopFramework = sharedFrameworkConnection()

/**
 * Route `invokeDesktop(command, args)` to the framework service of the same
 * name in the Electrobun shell. The framework client loads lazily so the
 * browser bundle never fetches it.
 */
export function createDesktopInvoker(options: {
  shell: DesktopShell
  connectFramework?: () => Promise<FrameworkServiceClient>
}) {
  const connectFramework = options.connectFramework
    ? sharedFrameworkConnection(options.connectFramework)
    : connectDesktopFramework
  return async function invokeDesktopCommand<T>(
    command: string,
    args?: Record<string, unknown>
  ): Promise<T> {
    if (options.shell !== 'electrobun') throw new Error('Desktop commands require Cortana Desktop')
    const result = await (await connectFramework()).invoke(command, args ?? {})
    if (result.ok) return result.value as T
    // A bridge error keeps the bridge's readable message.
    if (result.code === 'service_error') throw new Error(result.error.message)
    throw new Error(`Desktop command ${command} ${frameworkFailures[result.code] ?? 'failed'}`)
  }
}
