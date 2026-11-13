import { dirname } from 'node:path'
import { ServiceError, type createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import type { Sidecar } from '@adea-ai/app-framework/sidecar'
import { sidecarReplyValue } from '@adea-ai/app-framework/sidecar-services'

/**
 * Native dialogs for `desktop_path_pick`, `desktop_settings_import`,
 * `desktop_settings_export`, `desktop_database_backup`,
 * `desktop_database_restore` and `desktop_vault_export_start`. They use the
 * framework's `shell.pick-folder` and `shell.pick-files` services, so the
 * framework validates every picked path, and the Rust bridge uses the chosen
 * settings file, snapshot or vault. Electrobun 2.0.6 has no save dialog: for
 * the kinds that choose where to write a file the user picks a folder and the
 * bridge names a new file in it (`desktop_save_path_in`), so a save never
 * replaces an existing file.
 */
const OPEN_DIALOGS: Readonly<Record<string, { folder: boolean; extensions?: string[] }>> = {
  directory: { folder: true },
  'vault-export': { folder: true },
  'source-file': { folder: false },
  'oauth-client': { folder: false, extensions: ['json'] },
  'settings-import': { folder: false, extensions: ['json'] },
  'backup-import': { folder: false, extensions: ['sqlite3'] },
}

const SAVE_KINDS = new Set([
  'google-token',
  'github-token',
  'discord-token',
  'slack-token',
  'settings-export',
  'backup-export',
])

/** Bridge commands only the host calls, with a path it picked itself. */
export const PICKER_BRIDGE_COMMANDS = [
  'desktop_save_path_in',
  'desktop_settings_import_file',
  'desktop_settings_export_file',
  'desktop_database_backup_file',
  'desktop_database_restore_file',
  'desktop_vault_export_start_at',
] as const

/**
 * Rust bounds a backup or restore run at two minutes plus two per GiB of the
 * database or snapshot (at most 8 GiB, so 18 minutes), with five seconds to
 * exit after SIGTERM. A restore first checks that every service is stopped
 * (up to five minutes). The host waits a minute longer than the sum.
 */
const SNAPSHOT_RUN_MS = 18 * 60_000 + 5_000
const RESTORE_TIMEOUT_MS = 5 * 60_000 + SNAPSHOT_RUN_MS + 60_000
const BACKUP_TIMEOUT_MS = SNAPSHOT_RUN_MS + 60_000

type Services<Principal> = ReturnType<typeof createServiceRegistry<Principal>>

/** Reject a filesystem root or a top-level directory. */
export function selectedPath(path: string): string {
  const parent = dirname(path)
  if (parent === path || dirname(parent) === parent)
    throw new ServiceError('invalid_path', 'select an absolute path outside the filesystem root')
  if (path.split(/[\\/]/).some((segment) => segment === '.' || segment === '..'))
    throw new ServiceError('invalid_path', 'selected path must not contain relative components')
  return path
}

/**
 * Show the dialog for `kind`; resolves null when the user cancels. For a save
 * kind it resolves a new file path in the folder the user picked.
 */
async function pickPath<Principal>(
  services: Services<Principal>,
  bridge: Pick<Sidecar, 'call'>,
  principal: Principal,
  kind: string
): Promise<string | null> {
  const save = SAVE_KINDS.has(kind)
  const dialog = save
    ? { folder: true }
    : Object.hasOwn(OPEN_DIALOGS, kind)
      ? OPEN_DIALOGS[kind]
      : undefined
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
  if (path === undefined) return null
  const picked = selectedPath(path)
  if (!save) return picked
  return sidecarReplyValue(
    await bridge.call('desktop_save_path_in', { kind, folder: picked })
  ) as string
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

function parseApproval(value: unknown): boolean {
  if (
    typeof value !== 'object' ||
    value === null ||
    Object.keys(value).length !== 1 ||
    typeof (value as { approved?: unknown }).approved !== 'boolean'
  )
    throw new Error('Invalid input')
  return (value as { approved: boolean }).approved
}

type VaultExportRequest = { workspaces: string[]; dryRun: boolean; approved: boolean }

function parseVaultExport(value: unknown): VaultExportRequest {
  const request = value as Partial<VaultExportRequest> | null
  if (
    typeof request !== 'object' ||
    request === null ||
    Object.keys(request).length !== 3 ||
    !Array.isArray(request.workspaces) ||
    request.workspaces.some((workspace) => typeof workspace !== 'string') ||
    typeof request.dryRun !== 'boolean' ||
    typeof request.approved !== 'boolean'
  )
    throw new Error('Invalid input')
  return request as VaultExportRequest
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
      run: (principal, kind) => pickPath(services, bridge, principal, kind),
    }),
    services.register('desktop_settings_import', {
      parse: parseNone,
      authorize: (principal) => authorize(principal),
      async run(principal) {
        const path = await pickPath(services, bridge, principal, 'settings-import')
        if (path === null) return null
        return sidecarReplyValue(await bridge.call('desktop_settings_import_file', { path }))
      },
    }),
    services.register('desktop_settings_export', {
      parse: parseNone,
      authorize: (principal) => authorize(principal),
      async run(principal) {
        const path = await pickPath(services, bridge, principal, 'settings-export')
        if (path === null) return null
        return sidecarReplyValue(await bridge.call('desktop_settings_export_file', { path }))
      },
    }),
    services.register('desktop_database_backup', {
      parse: parseApproval,
      authorize: (principal) => authorize(principal),
      async run(principal, approved) {
        // Rust checks approval again; checking here keeps the dialog closed.
        if (!approved)
          throw new ServiceError('command_failed', 'database backup requires explicit approval')
        const path = await pickPath(services, bridge, principal, 'backup-export')
        if (path === null) return null
        return sidecarReplyValue(
          await bridge.call(
            'desktop_database_backup_file',
            { path, approved },
            { timeoutMs: BACKUP_TIMEOUT_MS }
          )
        )
      },
    }),
    services.register('desktop_database_restore', {
      parse: parseApproval,
      authorize: (principal) => authorize(principal),
      async run(principal, approved) {
        // Rust checks approval again; checking here keeps the dialog closed.
        if (!approved)
          throw new ServiceError('command_failed', 'database restore requires explicit approval')
        const path = await pickPath(services, bridge, principal, 'backup-import')
        if (path === null) return null
        return sidecarReplyValue(
          await bridge.call(
            'desktop_database_restore_file',
            { path, approved },
            { timeoutMs: RESTORE_TIMEOUT_MS }
          )
        )
      },
    }),
    services.register('desktop_vault_export_start', {
      parse: parseVaultExport,
      authorize: (principal) => authorize(principal),
      async run(principal, request) {
        // A dry run writes nothing; Rust checks approval again.
        if (!request.dryRun && !request.approved)
          throw new ServiceError('command_failed', 'vault export requires explicit approval')
        const output = await pickPath(services, bridge, principal, 'vault-export')
        if (output === null) return null
        return sidecarReplyValue(
          await bridge.call('desktop_vault_export_start_at', { ...request, output })
        )
      },
    }),
  ]
  return () => {
    for (const remove of unregister) remove()
  }
}
