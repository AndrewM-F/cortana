import { describe, expect, test } from 'bun:test'
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import {
  appLauncher,
  bridgeExecutable,
  cliExecutable,
  connectorWorkspace,
  createBridge,
  reconcileConnectors,
  STARTUP_BRIDGE_COMMANDS,
} from '../src/bun/bridge'
import { PICKER_BRIDGE_COMMANDS } from '../src/bun/desktop-pickers'
import {
  BRIDGE_CALL_TIMEOUT_MS,
  BRIDGE_COMMANDS,
  registerBridgeServices,
} from '../src/bun/desktop-services'

const authorize = (principal: string) => principal === 'app-window'

describe('bridge services', () => {
  test('the forwarded and host-only command lists match the Rust bridge', () => {
    const source = readFileSync(
      resolve(import.meta.dir, '../../desktop/core/src/bridge.rs'),
      'utf8'
    )
    const list = source.match(/pub const COMMANDS: &\[&str\] = &\[([^\]]*)\]/)?.[1] ?? ''
    const rust = [...list.matchAll(/"([a-z_]+)"/g)].map((match) => match[1])
    const served = [...BRIDGE_COMMANDS, ...PICKER_BRIDGE_COMMANDS, ...STARTUP_BRIDGE_COMMANDS]
    expect(rust).toHaveLength(served.length)
    expect(new Set(rust)).toEqual(new Set(served))
  })

  test('startup asks the bridge to reconcile connectors and logs a failure', async () => {
    const calls: unknown[][] = []
    const lines: string[] = []
    const reply = (ok: boolean) =>
      ({
        call: async (command: string, args?: unknown) => {
          calls.push([command, args])
          return ok
            ? { ok: true, value: null }
            : { ok: false, reason: 'command_failed', error: 'no runtime' }
        },
      }) as never
    await reconcileConnectors(reply(true), (line) => lines.push(line))
    await reconcileConnectors(reply(false), (line) => lines.push(line))
    expect(calls).toEqual([
      ['desktop_connector_reconcile', {}],
      ['desktop_connector_reconcile', {}],
    ])
    expect(lines).toEqual([
      'automatic connector environment reconciliation could not start: no runtime',
    ])
  })

  test('long runtime commands get their own host timeout', async () => {
    const calls: [string, unknown, unknown][] = []
    const services = createServiceRegistry<string>()
    registerBridgeServices({
      services,
      bridge: {
        call: async (command, args, options) => {
          calls.push([command, args, options])
          return { ok: true, value: null }
        },
      },
      authorize,
    })
    await services.dispatch(
      'desktop_services_action_all',
      { action: 'restart', approved: true },
      'app-window'
    )
    await services.dispatch('desktop_info', {}, 'app-window')
    expect(calls).toEqual([
      [
        'desktop_services_action_all',
        { action: 'restart', approved: true },
        { timeoutMs: 11 * 60_000 },
      ],
      ['desktop_info', {}, { timeoutMs: undefined }],
    ])
    for (const command of Object.keys(BRIDGE_CALL_TIMEOUT_MS))
      expect(BRIDGE_COMMANDS as readonly string[]).toContain(command)
  })

  test('the bridge and the runtime are bundled sidecars unless overridden for development', () => {
    const entry = join('/app', 'Resources', 'app', 'bun')
    const sidecars = join('/app', 'Resources', 'app', 'sidecars')
    expect(bridgeExecutable(entry, { CORTANA_DESKTOP_BRIDGE: '/dev/bridge' })).toBe('/dev/bridge')
    expect(bridgeExecutable(entry, {}, 'linux')).toBe(join(sidecars, 'cortana-desktop-bridge'))
    expect(bridgeExecutable(entry, {}, 'win32')).toBe(join(sidecars, 'cortana-desktop-bridge.exe'))
    expect(cliExecutable(entry, { CORTANA_DESKTOP_CLI: '/dev/cortana' })).toBe('/dev/cortana')
    expect(cliExecutable(entry, {}, 'linux')).toBe(join(sidecars, 'cortana'))
    expect(cliExecutable(entry, {}, 'win32')).toBe(join(sidecars, 'cortana.exe'))
    expect(connectorWorkspace(entry)).toBe(join('/app', 'Resources', 'app', 'cortana-connectors'))
  })

  test('start at login launches the launcher beside the bundled Bun', () => {
    const bin = join('/app', 'bin')
    expect(appLauncher(join(bin, 'bun'), 'linux')).toBe(join(bin, 'launcher'))
    expect(appLauncher(join(bin, 'bun.exe'), 'win32')).toBe(join(bin, 'launcher.exe'))
  })
})

// End to end against the real cargo-built bridge when it is present
// (`bun run stage` or a cargo build of cortana-desktop-bridge).
const realBridge = resolve(
  import.meta.dir,
  '../../desktop/src-tauri/target/debug',
  process.platform === 'win32' ? 'cortana-desktop-bridge.exe' : 'cortana-desktop-bridge'
)
// The runtime the bridge runs: root `cargo build --bin cortana`.
const realCli = resolve(
  import.meta.dir,
  '../../../target/debug',
  process.platform === 'win32' ? 'cortana.exe' : 'cortana'
)
describe.skipIf(!existsSync(realBridge))('real bridge', () => {
  test('serves desktop_info, the settings round trip and runtime commands through the host services', async () => {
    const home = mkdtempSync(join(tmpdir(), 'cortana-bridge-'))
    const config = join(home, 'cortana', 'config.toml')
    const services = createServiceRegistry<string>()
    const bridge = createBridge({
      executable: realBridge,
      cliExecutable: realCli,
      connectorWorkspace: resolve(
        import.meta.dir,
        '../../desktop/src-tauri/resources/cortana-connectors'
      ),
      desktopVersion: '0.70.6',
      autostartName: 'cortana-desktop-electrobun-test',
      appLauncher: join(home, 'launcher'),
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
      // Source jobs keep their history in the bridge and check ids first.
      expect(await services.dispatch('desktop_source_jobs_status', {}, 'app-window')).toEqual({
        ok: true,
        value: [],
      })
      expect(
        await services.dispatch('desktop_source_validation_status', { id: '../x' }, 'app-window')
      ).toEqual({
        ok: false,
        code: 'service_error',
        error: { code: 'command_failed', message: 'source validation job id is invalid' },
      })
      // Service status runs the bundled runtime the host passed to the bridge.
      const status = (await services.dispatch('desktop_services_status', {}, 'app-window')) as {
        ok: true
        value: { services: { name: string }[] }
      }
      expect(status.ok).toBe(true)
      expect(status.value.services.map((service) => service.name)).toEqual([
        'embedding',
        'server',
        'sync',
        'backup',
        'vault',
      ])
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
