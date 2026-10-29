import { describe, expect, test } from 'bun:test'
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import { createBridgeProcess } from '../src/bun/bridge'
import {
  BRIDGE_COMMANDS,
  parseCommandArgs,
  registerBridgeServices,
} from '../src/bun/desktop-services'

const fake = [process.execPath, join(import.meta.dir, 'fixtures', 'fake-bridge.ts')]
const authorize = (principal: string) => principal === 'app-window'

describe('bridge services', () => {
  test('dispatch a registered command through the bridge and keep command errors readable', async () => {
    const services = createServiceRegistry<string>()
    const bridge = createBridgeProcess({ command: fake })
    try {
      registerBridgeServices({ services, bridge, authorize, commands: ['echo', 'fail'] })
      expect(await services.dispatch('echo', { update: { a: 1 } }, 'app-window')).toEqual({
        ok: true,
        value: { ok: true, value: { update: { a: 1 } } },
      })
      expect(await services.dispatch('echo', undefined, 'app-window')).toEqual({
        ok: true,
        value: { ok: true, value: {} },
      })
      expect(await services.dispatch('fail', {}, 'app-window')).toEqual({
        ok: true,
        value: { ok: false, error: 'settings validation failed' },
      })
      expect(await services.dispatch('echo', {}, 'other-window')).toEqual({
        ok: false,
        code: 'unauthorized',
      })
      expect(await services.dispatch('echo', [1], 'app-window')).toEqual({
        ok: false,
        code: 'invalid_input',
      })
      expect(await services.dispatch('desktop_update_install', {}, 'app-window')).toEqual({
        ok: false,
        code: 'unknown_service',
      })
    } finally {
      bridge.stop()
    }
  })

  test('accept only plain argument objects', () => {
    expect(parseCommandArgs(null)).toEqual({})
    expect(parseCommandArgs({ enabled: true })).toEqual({ enabled: true })
    for (const invalid of [
      'x',
      1,
      [],
      new Date(),
      Object.fromEntries(Array.from({ length: 33 }, (_, index) => [`k${index}`, index])),
    ])
      expect(() => parseCommandArgs(invalid)).toThrow()
  })

  test('the served command list matches the Rust bridge', () => {
    const source = readFileSync(
      resolve(import.meta.dir, '../../desktop/core/src/bridge.rs'),
      'utf8'
    )
    const list = source.match(/pub const COMMANDS: &\[&str\] = &\[([^\]]*)\]/)?.[1] ?? ''
    expect([...list.matchAll(/"([a-z_]+)"/g)].map((match) => match[1])).toEqual([
      ...BRIDGE_COMMANDS,
    ])
  })
})

// End to end against the real cargo-built bridge when it is present
// (`bun run stage` or a cargo build of cortana-desktop-bridge).
const realBridge = resolve(
  import.meta.dir,
  '../../desktop/src-tauri/target/debug',
  process.platform === 'win32' ? 'cortana-desktop-bridge.exe' : 'cortana-desktop-bridge'
)
describe.skipIf(!existsSync(realBridge))('real bridge', () => {
  test('serves desktop_info and the settings round trip through the host services', async () => {
    const home = mkdtempSync(join(tmpdir(), 'cortana-bridge-'))
    const config = join(home, 'cortana', 'config.toml')
    const services = createServiceRegistry<string>()
    const bridge = createBridgeProcess({
      command: [realBridge, '--desktop-version', '0.70.6'],
      env: { ...Bun.env, CORTANA_CONFIG: config },
    })
    try {
      registerBridgeServices({ services, bridge, authorize })
      const info = await services.dispatch('desktop_info', undefined, 'app-window')
      expect(info).toMatchObject({
        ok: true,
        value: { ok: true, value: { desktop_version: '0.70.6', autostart_enabled: false } },
      })
      const loaded = (await services.dispatch('desktop_settings_get', {}, 'app-window')) as {
        ok: true
        value: { ok: true; value: Record<string, unknown> }
      }
      expect(loaded.value.ok).toBe(true)
      const snapshot = loaded.value.value
      expect(snapshot.config_path).toBe(config)
      const update = Object.fromEntries(
        [
          'workspaces',
          'sources',
          'auth_principals',
          'embedding',
          'query',
          'memory',
          'ingestion',
          'runtime',
        ].map((key) => [key, snapshot[key]])
      )
      const saved = await services.dispatch('desktop_settings_save', { update }, 'app-window')
      expect(saved).toMatchObject({ ok: true, value: { ok: true } })
      expect(existsSync(config)).toBe(true)
      const invalid = await services.dispatch('desktop_settings_save', { update: {} }, 'app-window')
      expect(invalid).toMatchObject({ ok: true, value: { ok: false } })
    } finally {
      bridge.stop()
      rmSync(home, { recursive: true, force: true })
    }
  })
})
