import { describe, expect, test } from 'bun:test'
import { join } from 'node:path'
import { registerNativeUtilities } from '@adea-ai/app-framework/native-utilities'
import { createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import type { PickFilesRequest } from '@adea-ai/app-framework/native-utilities'
import { registerPickerServices, selectedPath } from '../src/bun/desktop-pickers'

const home = join(process.cwd(), 'fixtures', 'home')
const authorize = (principal: string) => principal === 'app-window'

function host(options: { folders?: string[]; files?: string[]; reply?: unknown }) {
  const services = createServiceRegistry<string>()
  const fileRequests: PickFilesRequest[] = []
  const bridgeCalls: unknown[][] = []
  registerNativeUtilities({
    services,
    info: { name: 'Cortana', version: '1.0.0', platform: process.platform },
    authorize,
    openExternal: () => true,
    pickFolder: async () => options.folders ?? [],
    pickFiles: async (request) => {
      fileRequests.push(request)
      return options.files ?? []
    },
  })
  registerPickerServices({
    services,
    authorize,
    bridge: {
      call: async (command: string, args?: Record<string, unknown>, ...rest: unknown[]) => {
        bridgeCalls.push([command, args, ...rest])
        return (options.reply ?? { ok: true, value: { imported: true } }) as never
      },
    },
  })
  return { services, fileRequests, bridgeCalls }
}

function hostWith(
  options: { folders?: string[] },
  call: (command: string, ...rest: unknown[]) => Promise<unknown>
) {
  const services = createServiceRegistry<string>()
  let folderRequests = 0
  registerNativeUtilities({
    services,
    info: { name: 'Cortana', version: '1.0.0', platform: process.platform },
    authorize,
    openExternal: () => true,
    pickFolder: async () => {
      folderRequests += 1
      return options.folders ?? []
    },
    pickFiles: async () => [],
  })
  registerPickerServices({
    services,
    authorize,
    bridge: { call: call as never },
  })
  return { services, folderRequests: () => folderRequests }
}

describe('desktop_path_pick', () => {
  test('opens a folder or a filtered file dialog for each open kind', async () => {
    const folder = join(home, 'notes')
    const file = join(home, 'client.json')
    const { services, fileRequests } = host({ folders: [folder], files: [file] })
    expect(
      await services.dispatch('desktop_path_pick', { kind: 'directory' }, 'app-window')
    ).toEqual({ ok: true, value: folder })
    expect(
      await services.dispatch('desktop_path_pick', { kind: 'oauth-client' }, 'app-window')
    ).toEqual({ ok: true, value: file })
    expect(
      await services.dispatch('desktop_path_pick', { kind: 'source-file' }, 'app-window')
    ).toEqual({ ok: true, value: file })
    expect(fileRequests).toEqual([{ extensions: ['json'], multiple: false }, { multiple: false }])
  })

  test('resolves null when the user cancels', async () => {
    const { services } = host({})
    expect(
      await services.dispatch('desktop_path_pick', { kind: 'directory' }, 'app-window')
    ).toEqual({ ok: true, value: null })
  })

  test('a save kind names a new file in the folder the user picked', async () => {
    const folder = join(home, 'tokens')
    const { services, bridgeCalls } = host({
      folders: [folder],
      reply: { ok: true, value: join(folder, 'cortana-github-token-2.json') },
    })
    expect(
      await services.dispatch('desktop_path_pick', { kind: 'github-token' }, 'app-window')
    ).toEqual({ ok: true, value: join(folder, 'cortana-github-token-2.json') })
    expect(bridgeCalls).toEqual([['desktop_save_path_in', { kind: 'github-token', folder }]])
  })

  test('rejects unknown kinds, bad input and other principals', async () => {
    const { services } = host({})
    expect(
      await services.dispatch('desktop_path_pick', { kind: 'toString' }, 'app-window')
    ).toMatchObject({ ok: false, error: { message: 'unsupported native path picker' } })
    expect(await services.dispatch('desktop_path_pick', {}, 'app-window')).toEqual({
      ok: false,
      code: 'invalid_input',
    })
    expect(
      await services.dispatch('desktop_path_pick', { kind: 'directory' }, 'other-window')
    ).toEqual({ ok: false, code: 'unauthorized' })
  })

  test('refuses a filesystem root or top-level directory', () => {
    expect(selectedPath(join(home, 'notes'))).toBe(join(home, 'notes'))
    for (const path of ['/', '/Users'])
      expect(() => selectedPath(path)).toThrow('outside the filesystem root')
  })
})

describe('desktop_settings_import', () => {
  test('asks the bridge to import the JSON file the user picked', async () => {
    const file = join(home, 'cortana-settings.json')
    const { services, fileRequests, bridgeCalls } = host({ files: [file] })
    expect(await services.dispatch('desktop_settings_import', undefined, 'app-window')).toEqual({
      ok: true,
      value: { imported: true },
    })
    expect(fileRequests).toEqual([{ extensions: ['json'], multiple: false }])
    expect(bridgeCalls).toEqual([['desktop_settings_import_file', { path: file }]])
  })

  test('does nothing when cancelled and keeps the bridge error readable', async () => {
    const cancelled = host({})
    expect(await cancelled.services.dispatch('desktop_settings_import', {}, 'app-window')).toEqual({
      ok: true,
      value: null,
    })
    expect(cancelled.bridgeCalls).toEqual([])
    const failed = host({
      files: [join(home, 'cortana-settings.json')],
      reply: { ok: false, reason: 'command_failed', error: 'parse portable settings: bad' },
    })
    expect(await failed.services.dispatch('desktop_settings_import', {}, 'app-window')).toEqual({
      ok: false,
      code: 'service_error',
      error: { code: 'command_failed', message: 'parse portable settings: bad' },
    })
    expect(
      await failed.services.dispatch('desktop_settings_import', { path: '/etc/x' }, 'app-window')
    ).toEqual({ ok: false, code: 'invalid_input' })
  })
})

describe('desktop_settings_export', () => {
  test('exports to the file the bridge names in the picked folder', async () => {
    const folder = join(home, 'exports')
    const path = join(folder, 'cortana-settings-2026-10-29.json')
    const calls: unknown[][] = []
    const { services } = hostWith({ folders: [folder] }, async (command, args) => {
      calls.push([command, args])
      return command === 'desktop_save_path_in'
        ? { ok: true, value: path }
        : { ok: true, value: { path } }
    })
    expect(await services.dispatch('desktop_settings_export', undefined, 'app-window')).toEqual({
      ok: true,
      value: { path },
    })
    expect(calls).toEqual([
      ['desktop_save_path_in', { kind: 'settings-export', folder }],
      ['desktop_settings_export_file', { path }],
    ])
  })

  test('does nothing when cancelled', async () => {
    const { services, bridgeCalls } = host({})
    expect(await services.dispatch('desktop_settings_export', {}, 'app-window')).toEqual({
      ok: true,
      value: null,
    })
    expect(bridgeCalls).toEqual([])
  })
})

describe('desktop_database_backup', () => {
  test('backs up into the picked folder, only after approval', async () => {
    const folder = join(home, 'backups')
    const path = join(folder, 'cortana-backup-2026-10-29.sqlite3')
    const calls: unknown[][] = []
    const { services, folderRequests } = hostWith({ folders: [folder] }, async (...call) => {
      calls.push(call)
      return call[0] === 'desktop_save_path_in'
        ? { ok: true, value: path }
        : { ok: true, value: { action: 'backup', path } }
    })
    expect(
      await services.dispatch('desktop_database_backup', { approved: false }, 'app-window')
    ).toMatchObject({ ok: false, error: { message: 'database backup requires explicit approval' } })
    expect(folderRequests()).toBe(0)
    expect(
      await services.dispatch('desktop_database_backup', { approved: true }, 'app-window')
    ).toEqual({ ok: true, value: { action: 'backup', path } })
    expect(calls).toEqual([
      ['desktop_save_path_in', { kind: 'backup-export', folder }],
      [
        'desktop_database_backup_file',
        { path, approved: true },
        { timeoutMs: (18 * 60 + 5 + 60) * 1000 },
      ],
    ])
  })
})

describe('desktop_database_restore', () => {
  test('restores the snapshot the user picked, only after approval', async () => {
    const snapshot = join(home, 'cortana-backup.sqlite3')
    const { services, fileRequests, bridgeCalls } = host({ files: [snapshot] })
    expect(
      await services.dispatch('desktop_database_restore', { approved: false }, 'app-window')
    ).toEqual({
      ok: false,
      code: 'service_error',
      error: { code: 'command_failed', message: 'database restore requires explicit approval' },
    })
    expect(fileRequests).toEqual([])
    expect(
      await services.dispatch('desktop_database_restore', { approved: true }, 'app-window')
    ).toEqual({ ok: true, value: { imported: true } })
    expect(fileRequests).toEqual([{ extensions: ['sqlite3'], multiple: false }])
    expect(bridgeCalls).toEqual([
      [
        'desktop_database_restore_file',
        { path: snapshot, approved: true },
        { timeoutMs: (5 * 60 + 18 * 60 + 5 + 60) * 1000 },
      ],
    ])
    expect(await services.dispatch('desktop_database_restore', {}, 'app-window')).toEqual({
      ok: false,
      code: 'invalid_input',
    })
  })

  test('does nothing when cancelled', async () => {
    const { services, bridgeCalls } = host({})
    expect(
      await services.dispatch('desktop_database_restore', { approved: true }, 'app-window')
    ).toEqual({ ok: true, value: null })
    expect(bridgeCalls).toEqual([])
  })
})

describe('desktop_vault_export_start', () => {
  test('exports into the folder the user picked; a real export needs approval first', async () => {
    const vault = join(home, 'vault')
    const { services, bridgeCalls } = host({ folders: [vault] })
    const request = { workspaces: ['work'], dryRun: false, approved: false }
    expect(
      await services.dispatch('desktop_vault_export_start', request, 'app-window')
    ).toMatchObject({ ok: false, error: { message: 'vault export requires explicit approval' } })
    expect(bridgeCalls).toEqual([])
    const dryRun = { workspaces: ['work'], dryRun: true, approved: false }
    expect(
      await services.dispatch('desktop_vault_export_start', dryRun, 'app-window')
    ).toMatchObject({ ok: true })
    expect(bridgeCalls).toEqual([['desktop_vault_export_start_at', { ...dryRun, output: vault }]])
    expect(
      await services.dispatch('desktop_vault_export_start', { workspaces: [1] }, 'app-window')
    ).toEqual({ ok: false, code: 'invalid_input' })
  })

  test('does nothing when cancelled', async () => {
    const { services, bridgeCalls } = host({})
    const request = { workspaces: ['work'], dryRun: false, approved: true }
    expect(await services.dispatch('desktop_vault_export_start', request, 'app-window')).toEqual({
      ok: true,
      value: null,
    })
    expect(bridgeCalls).toEqual([])
  })
})
