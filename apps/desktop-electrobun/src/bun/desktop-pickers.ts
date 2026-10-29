import { dirname } from 'node:path'
import { ServiceError, type createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import type { Sidecar } from '@adea-ai/app-framework/sidecar'

/**
 * Native dialogs for `desktop_path_pick` and `desktop_settings_import`. They
 * use the framework's `shell.pick-folder` and `shell.pick-files` services, so
 * the framework validates every picked path, and the Rust bridge reads the
 * chosen settings file. Electrobun 2.0.5 has no save dialog, so the kinds that
 * choose where to write a file are not available in this shell yet.
 */
const OPEN_DIALOGS: Readonly<Record<string, { folder: boolean; extensions?: string[] }>> = {
  directory: { folder: true },
  'vault-export': { folder: true },
  'source-file': { folder: false },
  'oauth-client': { folder: false, extensions: ['json'] },
  'settings-import': { folder: false, extensions: ['json'] },
  'backup-import': { folder: false, extensions: ['sqlite3'] },
}

const SAVE_DIALOGS = new Set([
  'google-token',
  'github-token',
  'discord-token',
  'slack-token',
  'settings-export',
  'backup-export',
])

/** Bridge commands only the host calls, with a path it picked itself. */
export const PICKER_BRIDGE_COMMANDS = ['desktop_settings_import_file'] as const

type Services<Principal> = ReturnType<typeof createServiceRegistry<Principal>>

/** Reject a filesystem root or a top-level directory, as the Tauri picker does. */
export function selectedPath(path: string): string {
  const parent = dirname(path)
  if (parent === path || dirname(parent) === parent)
    throw new ServiceError('invalid_path', 'select an absolute path outside the filesystem root')
  if (path.split(/[\\/]/).some((segment) => segment === '.' || segment === '..'))
    throw new ServiceError('invalid_path', 'selected path must not contain relative components')
  return path
}

/** Show the dialog for `kind`; resolves null when the user cancels. */
export async function pickPath<Principal>(
  services: Services<Principal>,
  principal: Principal,
  kind: string
): Promise<string | null> {
  if (SAVE_DIALOGS.has(kind))
    throw new ServiceError(
      'unsupported',
      'Choosing where to save a file is not available in this Cortana Desktop build yet'
    )
  const dialog = Object.hasOwn(OPEN_DIALOGS, kind) ? OPEN_DIALOGS[kind] : undefined
  if (!dialog) throw new ServiceError('unsupported', 'unsupported native path picker')
  const result = dialog.folder
    ? await services.dispatch('shell.pick-folder', {}, principal)
    : await services.dispatch(
        'shell.pick-files',
        dialog.extensions ? { extensions: dialog.extensions } : {},
        principal
      )
  if (!result.ok) throw new ServiceError('dialog_failed', 'The native file dialog failed')
  const [path] = (result.value as { paths: string[] }).paths
  return path === undefined ? null : selectedPath(path)
}

function parseKind(value: unknown): string {
  if (
    typeof value !== 'object' ||
    value === null ||
    Object.keys(value).length !== 1 ||
    typeof (value as { kind?: unknown }).kind !== 'string'
  )
    throw new Error('Invalid input')
  return (value as { kind: string }).kind
}

function parseNone(value: unknown): null {
  if (
    value !== undefined &&
    value !== null &&
    (typeof value !== 'object' || Array.isArray(value) || Object.keys(value).length > 0)
  )
    throw new Error('Invalid input')
  return null
}

export function registerPickerServices<Principal>(options: {
  services: Services<Principal>
  bridge: Pick<Sidecar, 'call'>
  authorize(principal: Principal): boolean
}): () => void {
  const { services, bridge, authorize } = options
  const unregister = [
    services.register('desktop_path_pick', {
      parse: parseKind,
      authorize: (principal) => authorize(principal),
      run: (principal, kind) => pickPath(services, principal, kind),
    }),
    services.register('desktop_settings_import', {
      parse: parseNone,
      authorize: (principal) => authorize(principal),
      async run(principal) {
        const path = await pickPath(services, principal, 'settings-import')
        if (path === null) return null
        const reply = await bridge.call('desktop_settings_import_file', { path })
        if (reply.ok) return reply.value
        throw new ServiceError(reply.reason, reply.error)
      },
    }),
  ]
  return () => {
    for (const remove of unregister) remove()
  }
}
