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
  const bridgeCalls: [string, unknown][] = []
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
      call: async (command: string, args?: Record<string, unknown>) => {
        bridgeCalls.push([command, args])
        return (options.reply ?? { ok: true, value: { imported: true } }) as never
      },
    },
  })
  return { services, fileRequests, bridgeCalls }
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

  test('explains that save dialogs are not available yet and rejects unknown kinds', async () => {
    const { services } = host({})
    expect(
      await services.dispatch('desktop_path_pick', { kind: 'github-token' }, 'app-window')
    ).toEqual({
      ok: false,
      code: 'service_error',
      error: {
        code: 'unsupported',
        message: 'Choosing where to save a file is not available in this Cortana Desktop build yet',
      },
    })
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
