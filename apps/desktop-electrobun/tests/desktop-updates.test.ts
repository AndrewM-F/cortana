import { describe, expect, test } from 'bun:test'
import { parseReleaseConfig } from '@adea-ai/app-framework/release-config'
import { createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import releaseConfig from '../release-config.json' with { type: 'json' }
import { appConfig } from '../src/app-config'
import { BRIDGE_NAME, CLI_NAME } from '../src/bun/bridge'
import {
  createUpdater,
  discoveryNames,
  installTarget,
  registerUpdateServices,
  updatePlatform,
  updateTrust,
} from '../src/bun/desktop-updates'

type State = {
  phase:
    | 'idle'
    | 'checking'
    | 'current'
    | 'available'
    | 'downloading'
    | 'staging'
    | 'staged'
    | 'failed'
  currentVersion: string
  availableVersion: string | null
  error: string | null
}

function fakeManager(initial: Partial<State> = {}) {
  let state: State = {
    phase: 'idle',
    currentVersion: '1.2.3',
    availableVersion: null,
    error: null,
    ...initial,
  }
  let channel: 'stable' | 'pre-release' | 'dev' = 'stable'
  const calls: unknown[] = []
  return {
    calls,
    set(next: Partial<State>) {
      state = { ...state, ...next }
    },
    manager: {
      status: () => state,
      readChannel: async () => channel,
      saveChannel: async (next: typeof channel) => {
        calls.push(['saveChannel', next])
        channel = next
        return next
      },
      check: async () => {
        calls.push(['check'])
        state = { ...state, phase: 'available', availableVersion: '1.3.0' }
        return state
      },
      install: async (request: { approved: boolean; expectedVersion: string }) => {
        calls.push(['install', request])
        state = { ...state, phase: 'staged' }
        return state
      },
    },
  }
}

describe('release identity', () => {
  test('release-config.json matches the app and declares both sidecars', () => {
    const parsed = parseReleaseConfig(releaseConfig)
    expect(releaseConfig.appName).toBe(appConfig.name)
    expect(releaseConfig.appId).toBe(appConfig.identifier)
    expect(new Set(parsed.sidecars)).toEqual(new Set([BRIDGE_NAME, CLI_NAME]))
    expect(parsed.releasePleaseManifestPath).toBe('apps/web/package.json')
  })

  test('each channel discovers the descriptor release-config.json signs for the platform', () => {
    for (const platform of ['macos-arm64', 'windows-x64', 'linux-x64'] as const) {
      const names = discoveryNames(platform)
      expect(releaseConfig.stableDiscoveryAssets).toContain(names.stable)
      expect(releaseConfig.dailyDiscoveryAssets).toContain(names['pre-release'])
      expect(releaseConfig.devDiscoveryAssets).toContain(names.dev)
      const descriptors = releaseConfig.descriptors as Record<string, { channel: string }>
      expect(descriptors[names.stable]?.channel).toBe('stable')
      expect(descriptors[names['pre-release']]?.channel).toBe('daily')
      expect(descriptors[names.dev]?.channel).toBe('dev')
    }
  })

  test('only the released platforms update, and the swap targets the installed tree', () => {
    expect(updatePlatform('darwin', 'arm64')).toBe('macos-arm64')
    expect(updatePlatform('win32', 'x64')).toBe('windows-x64')
    expect(updatePlatform('linux', 'x64')).toBe('linux-x64')
    expect(updatePlatform('darwin', 'x64')).toBeNull()
    expect(updatePlatform('linux', 'arm64')).toBeNull()
    const mac = '/Applications/Cortana.app/Contents/Resources/app/bun'
    expect(installTarget(mac, 'macos-arm64')).toBe('/Applications/Cortana.app')
    const linux = '/opt/cortana/Cortana/Resources/app/bun'
    expect(installTarget(linux, 'linux-x64')).toBe('/opt/cortana/Cortana')
  })

  test('trust needs a configured key and binds the app, repository and platform', () => {
    expect(updateTrust('macos-arm64', {})).toBeNull()
    const trust = updateTrust('windows-x64', { k1: 'cHVibGlj' })
    expect(trust).toMatchObject({
      appId: 'ai.cortana.desktop.electrobun',
      repository: 'adea-ai/cortana',
      platform: 'win32',
      arch: 'x64',
    })
    expect([...trust!.keys]).toEqual([['k1', 'cHVibGlj']])
  })
})

function options(manager: ReturnType<typeof fakeManager>['manager'] | null) {
  const restarts: string[] = []
  let aborts = 0
  const updater = createUpdater({
    currentVersion: '1.2.3',
    manager,
    restart: async (version) => {
      restarts.push(version)
    },
    abortDownload: () => {
      aborts += 1
    },
  })
  return { updater, restarts, aborts: () => aborts }
}

describe('updater', () => {
  test('reports the Tauri snapshot shape and maps the framework phases', async () => {
    const fake = fakeManager()
    const { updater } = options(fake.manager)
    expect(updater.status()).toMatchObject({
      current_version: '1.2.3',
      available_version: null,
      phase: 'idle',
      downloaded_bytes: 0,
      total_bytes: null,
      restart_required: false,
      github_url: 'https://github.com/adea-ai/cortana/releases',
    })
    expect(updater.status().changelog).toContain('Changelog')
    expect(await updater.check()).toMatchObject({ phase: 'available', available_version: '1.3.0' })
    fake.set({ phase: 'staging' })
    expect(updater.status().phase).toBe('installing')
    fake.set({ phase: 'staged' })
    expect(updater.status()).toMatchObject({
      phase: 'installed',
      restart_required: true,
      github_url: 'https://github.com/adea-ai/cortana/releases/tag/v1.3.0',
    })
  })

  test('installs only the approved version and restarts when asked', async () => {
    const fake = fakeManager({ phase: 'available', availableVersion: '1.3.0' })
    const { updater, restarts } = options(fake.manager)
    await expect(
      updater.install({ expectedVersion: '1.3.0', approved: false, restart: true })
    ).rejects.toThrow('explicit approval')
    expect(fake.calls).toEqual([])
    expect(
      await updater.install({ expectedVersion: '1.3.0', approved: true, restart: true })
    ).toMatchObject({ phase: 'installed', restart_required: true })
    expect(fake.calls).toEqual([['install', { approved: true, expectedVersion: '1.3.0' }]])
    expect(restarts).toEqual(['1.3.0'])
  })

  test('cancelling aborts only a download, which then reads as cancelled', async () => {
    const fake = fakeManager({ phase: 'available', availableVersion: '1.3.0' })
    const { updater, aborts } = options(fake.manager)
    expect((await updater.cancel()).phase).toBe('available')
    expect(aborts()).toBe(0)
    fake.set({ phase: 'downloading' })
    expect((await updater.cancel()).phase).toBe('cancelling')
    expect(aborts()).toBe(1)
    fake.set({ phase: 'failed', availableVersion: null, error: 'Update staging failed.' })
    expect(updater.status()).toMatchObject({ phase: 'cancelled', error: null })
    expect((await updater.check()).phase).toBe('available')
  })

  test('without a trusted key or platform, updates are unavailable', async () => {
    const { updater } = options(null)
    expect((await updater.check()).phase).toBe('unavailable')
    expect(await updater.channel()).toBe('stable')
    await expect(updater.saveChannel('dev')).rejects.toThrow('not available')
  })
})

describe('update services', () => {
  test('keep the Tauri command names and arguments', async () => {
    const fake = fakeManager()
    const services = createServiceRegistry<string>()
    registerUpdateServices({
      services,
      authorize: (principal) => principal === 'app-window',
      updater: createUpdater({
        currentVersion: '1.2.3',
        manager: fake.manager,
        restart: async () => {},
        abortDownload: () => {},
      }),
    })
    const call = (name: string, input?: unknown, principal = 'app-window') =>
      services.dispatch(name, input, principal)
    expect(await call('desktop_update_channel')).toEqual({ ok: true, value: 'stable' })
    expect(await call('desktop_update_channel_save', { channel: 'pre-release' })).toEqual({
      ok: true,
      value: 'pre-release',
    })
    expect(await call('desktop_update_channel_save', { channel: 'nightly' })).toEqual({
      ok: false,
      code: 'invalid_input',
    })
    expect(await call('desktop_update_check')).toMatchObject({
      ok: true,
      value: { phase: 'available' },
    })
    expect(
      await call('desktop_update_install', { expectedVersion: '1.3.0', approved: true })
    ).toEqual({ ok: false, code: 'invalid_input' })
    expect(
      await call('desktop_update_install', {
        expectedVersion: '1.3.0',
        approved: true,
        restart: false,
      })
    ).toMatchObject({ ok: true, value: { phase: 'installed' } })
    expect(await call('desktop_update_cancel')).toMatchObject({ ok: true })
    expect(await call('desktop_update_status', undefined, 'other-window')).toEqual({
      ok: false,
      code: 'unauthorized',
    })
  })
})
