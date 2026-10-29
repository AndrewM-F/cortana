import { describe, expect, test } from 'bun:test'
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import { bridgeExecutable, createBridge } from '../src/bun/bridge'
import { PICKER_BRIDGE_COMMANDS } from '../src/bun/desktop-pickers'
import { BRIDGE_COMMANDS, registerBridgeServices } from '../src/bun/desktop-services'

const authorize = (principal: string) => principal === 'app-window'

describe('bridge services', () => {
  test('the forwarded and host-only command lists match the Rust bridge', () => {
    const source = readFileSync(
      resolve(import.meta.dir, '../../desktop/core/src/bridge.rs'),
      'utf8'
    )
    const list = source.match(/pub const COMMANDS: &\[&str\] = &\[([^\]]*)\]/)?.[1] ?? ''
    const rust = [...list.matchAll(/"([a-z_]+)"/g)].map((match) => match[1])
    const served = [...BRIDGE_COMMANDS, ...PICKER_BRIDGE_COMMANDS]
    expect(rust).toHaveLength(served.length)
    expect(new Set(rust)).toEqual(new Set(served))
  })

  test('the bridge is the bundled sidecar unless overridden for development', () => {
    const entry = join('/app', 'Resources', 'app', 'bun')
    expect(bridgeExecutable(entry, { CORTANA_DESKTOP_BRIDGE: '/dev/bridge' })).toBe('/dev/bridge')
    expect(bridgeExecutable(entry, {}, 'linux')).toBe(
      join('/app', 'Resources', 'app', 'sidecars', 'cortana-desktop-bridge')
    )
    expect(bridgeExecutable(entry, {}, 'win32')).toBe(
      join('/app', 'Resources', 'app', 'sidecars', 'cortana-desktop-bridge.exe')
    )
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
  test('serves desktop_info, the settings round trip and runtime commands through the host services', async () => {
    const home = mkdtempSync(join(tmpdir(), 'cortana-bridge-'))
    const config = join(home, 'cortana', 'config.toml')
    const services = createServiceRegistry<string>()
    const bridge = createBridge({
      executable: realBridge,
      desktopVersion: '0.70.6',
      env: { ...Bun.env, CORTANA_CONFIG: config },
    })
    try {
      registerBridgeServices({ services, bridge, authorize })
      const info = await services.dispatch('desktop_info', undefined, 'app-window')
      expect(info).toMatchObject({
        ok: true,
        value: { desktop_version: '0.70.6', autostart_enabled: false },
      })
      const loaded = (await services.dispatch('desktop_settings_get', {}, 'app-window')) as {
        ok: true
        value: Record<string, unknown>
      }
      expect(loaded.ok).toBe(true)
      expect(loaded.value.config_path).toBe(config)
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
        ].map((key) => [key, loaded.value[key]])
      )
      expect(
        await services.dispatch('desktop_settings_save', { update }, 'app-window')
      ).toMatchObject({ ok: true })
      expect(existsSync(config)).toBe(true)
      // A Rust error reaches the caller with its readable message.
      const invalid = await services.dispatch('desktop_settings_save', { update: {} }, 'app-window')
      expect(invalid).toMatchObject({ ok: false, code: 'service_error' })
      expect(invalid).toHaveProperty(
        'error.message',
        expect.stringContaining('invalid arguments for desktop_settings_save')
      )
      // Runtime proxy commands validate in Rust before any request.
      expect(await services.dispatch('brain_document', { id: '../store' }, 'app-window')).toEqual({
        ok: false,
        code: 'service_error',
        error: { code: 'command_failed', message: 'invalid document id' },
      })
      expect(await services.dispatch('desktop_info', {}, 'other-window')).toEqual({
        ok: false,
        code: 'unauthorized',
      })
    } finally {
      bridge.stop()
      rmSync(home, { recursive: true, force: true })
    }
  })
})
