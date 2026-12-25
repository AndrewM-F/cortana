import { describe, expect, test } from 'bun:test'
import { existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import {
  bridgeExecutable,
  cliExecutable,
  connectorWorkspace,
  createBridge,
  reconcileConnectors,
  refreshServices,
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

  test('startup asks the bridge once to refresh services and logs what happened', async () => {
    const calls: unknown[][] = []
    const lines: string[] = []
    const replying = (reply: unknown) =>
      ({
        call: async (...call: unknown[]) => {
          calls.push(call)
          return reply
        },
      }) as never
    const log = (line: string) => lines.push(line)
    const value = { refreshed: [], postponed: [], skipped: ['vault'] }
    await refreshServices(replying({ ok: true, value }), log)
    expect(calls).toEqual([['desktop_services_refresh', {}, { timeoutMs: 360_000 }]])
    expect(lines).toEqual([])
    await refreshServices(
      replying({
        ok: true,
        value: { ...value, refreshed: ['server', 'sync'], postponed: ['embedding'] },
      }),
      log
    )
    await refreshServices(replying({ ok: false, error: 'daemon-reload failed' }), log)
    expect(calls).toHaveLength(3)
    expect(lines).toEqual([
      'updated background service definitions: server, sync',
      'background service definitions in use, left for the next launch: embedding',
      'background service definitions could not be brought up to date: daemon-reload failed',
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
    await services.dispatch('desktop_hardware_probe', {}, 'app-window')
    await services.dispatch('desktop_model_setup_plan', {}, 'app-window')
    await services.dispatch(
      'desktop_model_license_status',
      { model_id: 'Synthetic/Embed', catalog_digest: 'a'.repeat(64) },
      'app-window'
    )
    await services.dispatch(
      'desktop_model_license_accept',
      {
        model_id: 'Synthetic/Embed',
        catalog_digest: 'a'.repeat(64),
        data_directory_fingerprint: 'b'.repeat(64),
        approved: true,
      },
      'app-window'
    )
    await services.dispatch('desktop_runtime_environment_list', {}, 'app-window')
    await services.dispatch('desktop_runtime_environment_plan', { backend: 'cpu' }, 'app-window')
    await services.dispatch(
      'desktop_runtime_environment_install',
      { backend: 'cpu', approved: true, accept_plan: 'a'.repeat(64) },
      'app-window'
    )
    await services.dispatch(
      'desktop_runtime_environment_uninstall_plan',
      { environment: 'a'.repeat(64) },
      'app-window'
    )
    await services.dispatch(
      'desktop_runtime_environment_uninstall',
      { environment: 'a'.repeat(64), approved: true, accept_plan: 'b'.repeat(64) },
      'app-window'
    )
    await services.dispatch('desktop_info', {}, 'app-window')
    expect(calls).toEqual([
      [
        'desktop_services_action_all',
        { action: 'restart', approved: true },
        { timeoutMs: 16 * 60_000 },
      ],
      ['desktop_hardware_probe', {}, { timeoutMs: 20_000 }],
      ['desktop_model_setup_plan', {}, { timeoutMs: 25_000 }],
      [
        'desktop_model_license_status',
        { model_id: 'Synthetic/Embed', catalog_digest: 'a'.repeat(64) },
        { timeoutMs: 15_000 },
      ],
      [
        'desktop_model_license_accept',
        {
          model_id: 'Synthetic/Embed',
          catalog_digest: 'a'.repeat(64),
          data_directory_fingerprint: 'b'.repeat(64),
          approved: true,
        },
        { timeoutMs: 40_000 },
      ],
      ['desktop_runtime_environment_list', {}, { timeoutMs: 20_000 }],
      ['desktop_runtime_environment_plan', { backend: 'cpu' }, { timeoutMs: 45_000 }],
      [
        'desktop_runtime_environment_install',
        { backend: 'cpu', approved: true, accept_plan: 'a'.repeat(64) },
        { timeoutMs: 45_000 },
      ],
      [
        'desktop_runtime_environment_uninstall_plan',
        { environment: 'a'.repeat(64) },
        { timeoutMs: 20_000 },
      ],
      [
        'desktop_runtime_environment_uninstall',
        { environment: 'a'.repeat(64), approved: true, accept_plan: 'b'.repeat(64) },
        { timeoutMs: 20_000 },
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
})

// End to end against the real cargo-built bridge when it is present
// (`bun run stage` or a cargo build of cortana-desktop-bridge).
const realBridge = resolve(
  import.meta.dir,
  '../../desktop/core/target/debug',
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
    mkdirSync(join(home, 'cortana'), { recursive: true })
    writeFileSync(
      config,
      `data_dir = ${JSON.stringify(join(home, 'data'))}\n[auth]\nowner_token_native = false\n`
    )
    const services = createServiceRegistry<string>()
    const bridge = createBridge({
      executable: realBridge,
      cliExecutable: realCli,
      connectorWorkspace: resolve(import.meta.dir, '../build/cortana-connectors'),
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

describe.skipIf(!existsSync(realBridge) || !existsSync(realCli))('real source removal', () => {
  test('the host previews then purges only after approval through the bundled CLI', async () => {
    const home = mkdtempSync(join(tmpdir(), 'cortana-source-removal-'))
    const config = join(home, 'config.toml')
    const input = join(home, 'fixture.jsonl')
    writeFileSync(
      config,
      `data_dir = ${JSON.stringify(join(home, 'data'))}
[auth]
owner_token_native = false
[[sources]]
name = "notes"
kind = "filesystem"
project = "work"
root = ${JSON.stringify(home)}
`
    )
    writeFileSync(
      input,
      `${JSON.stringify({ source: 'notes', source_id: 'one', title: 'Fixture', content: 'retained source evidence', project: 'work' })}\n`
    )
    const seeded = Bun.spawnSync([realCli, '--config', config, '--offline', 'ingest', input])
    expect(seeded.exitCode).toBe(0)
    const services = createServiceRegistry<string>()
    const bridge = createBridge({
      executable: realBridge,
      cliExecutable: realCli,
      connectorWorkspace: home,
      desktopVersion: '0.75.0',
      autostartName: 'cortana-source-removal-test',
      appLauncher: join(home, 'launcher'),
      env: { ...Bun.env, CORTANA_CONFIG: config },
    })
    try {
      registerBridgeServices({ services, bridge, authorize })
      const preview = await services.dispatch(
        'desktop_source_remove',
        { source: 'notes', plan: true, approved: false },
        'app-window'
      )
      expect(preview).toMatchObject({ ok: true, value: { documents: 1, chunks: 1 } })
      if (!preview.ok) throw new Error('source preview failed')
      const expectedFingerprint = (preview.value as { configuration_fingerprint: string })
        .configuration_fingerprint
      expect(typeof expectedFingerprint).toBe('string')
      expect(
        await services.dispatch(
          'desktop_source_remove',
          { source: 'notes', plan: false, approved: true },
          'app-window'
        )
      ).toMatchObject({
        ok: false,
        code: 'service_error',
        error: { message: 'Source purge requires a current preview receipt' },
      })
      expect(
        await services.dispatch(
          'desktop_source_remove',
          { source: 'notes', plan: false, approved: false },
          'app-window'
        )
      ).toMatchObject({ ok: false, code: 'service_error' })
      expect(
        await services.dispatch(
          'desktop_source_remove',
          { source: 'notes', plan: true, approved: false },
          'app-window'
        )
      ).toMatchObject({ ok: true, value: { documents: 1, chunks: 1 } })
      expect(
        await services.dispatch(
          'desktop_source_remove',
          { source: 'notes', plan: false, approved: true, expectedFingerprint },
          'app-window'
        )
      ).toMatchObject({ ok: true, value: { purged: true, deleted_documents: 1 } })
      expect(readFileSync(config, 'utf8')).not.toContain('name = "notes"')
    } finally {
      bridge.stop()
      rmSync(home, { recursive: true, force: true })
    }
  })
})
