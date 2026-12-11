import { describe, expect, test } from 'bun:test'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import {
  SMOKE_RESULT_PREFIX,
  createRendererWatch,
  runDesktopSmoke,
  smokeRequested,
} from '../src/bun/smoke'
import {
  buildDirectoryName,
  findLauncher,
  hostedMacInstallerHandoff,
  parseSmokeOptions,
  smokeVerdict,
} from '../scripts/smoke'

const info = {
  desktop_version: '1.2.3',
  backend_origin: 'http://127.0.0.1:7331',
  autostart_enabled: false,
  platform: 'linux',
}

describe('host smoke hook', () => {
  test('runs only when CORTANA_DESKTOP_SMOKE is exactly 1', () => {
    expect(smokeRequested({ CORTANA_DESKTOP_SMOKE: '1' })).toBe(true)
    expect(smokeRequested({ CORTANA_DESKTOP_SMOKE: 'true' })).toBe(false)
    expect(smokeRequested({})).toBe(false)
  })

  test('passes with the bridge desktop_info reply and prints it on the marker line', async () => {
    const lines: string[] = []
    const requests: string[] = []
    const passed = await runDesktopSmoke({
      bridge: {
        call: async (command: string) => {
          requests.push(command)
          return { ok: true as const, value: info }
        },
      },
      expectedVersion: '1.2.3',
      write: (line) => lines.push(line),
    })
    expect(passed).toBe(true)
    expect(requests).toEqual(['desktop_info'])
    expect(lines.at(-1)).toBe(`${SMOKE_RESULT_PREFIX}pass ${JSON.stringify(info)}`)
  })

  test('fails on a bridge error, a malformed reply or another version', async () => {
    for (const [reply, version] of [
      [{ ok: false as const, reason: 'unavailable' as const, error: 'bridge missing' }, '1.2.3'],
      [{ ok: true as const, value: { desktop_version: '1.2.3' } }, '1.2.3'],
      [{ ok: true as const, value: info }, '9.9.9'],
    ] as const) {
      const lines: string[] = []
      const passed = await runDesktopSmoke({
        bridge: { call: async () => reply },
        expectedVersion: version,
        write: (line) => lines.push(line),
      })
      expect(passed).toBe(false)
      expect(smokeVerdict(lines.join('\n'))).toBe('fail')
    }
  })

  test('the renderer watch resolves on the first client request or on timeout', async () => {
    const watch = createRendererWatch()
    const pending = watch.wait(5_000)
    watch.observe('invoke')
    watch.observe('client')
    expect(await pending).toBe(true)
    expect(await createRendererWatch().wait(10)).toBe(false)
  })
})

describe('launcher smoke script', () => {
  test('uses the Electrobun dev build directory for each platform', () => {
    expect(buildDirectoryName('darwin', 'arm64')).toBe('dev-macos-arm64')
    expect(buildDirectoryName('win32', 'x64')).toBe('dev-win-x64')
    expect(buildDirectoryName('linux', 'x64')).toBe('dev-linux-x64')
    expect(() => buildDirectoryName('freebsd', 'x64')).toThrow()
  })

  test('selects the actual stable payload instead of a development build', () => {
    expect(buildDirectoryName('win32', 'x64', 'stable')).toBe('stable-win-x64')
    expect(buildDirectoryName('darwin', 'arm64', 'stable')).toBe('stable-macos-arm64')
    expect(buildDirectoryName('linux', 'x64', 'stable')).toBe('stable-linux-x64')
    expect(parseSmokeOptions(['--environment=stable', '--timeout-ms=5000'])).toEqual({
      environment: 'stable',
      timeoutMs: 5000,
    })
    expect(() => parseSmokeOptions(['--environment=beta'])).toThrow()
    expect(() => parseSmokeOptions(['--environment=../stable'])).toThrow()
  })

  test('requires exactly one native launcher', () => {
    const mac = 'build/dev-macos-arm64/Cortana-dev.app/Contents/MacOS/launcher'
    expect(findLauncher([mac, 'build/dev-macos-arm64/Cortana-dev.app/Contents/MacOS/bun'])).toBe(
      mac
    )
    expect(findLauncher(['C:\\build\\dev-win-x64\\Cortana-dev\\bin\\launcher.exe'])).toBe(
      'C:\\build\\dev-win-x64\\Cortana-dev\\bin\\launcher.exe'
    )
    expect(() => findLauncher([])).toThrow('found 0')
    expect(() => findLauncher(['a/launcher', 'b/launcher'])).toThrow('found 2')
    expect(() => findLauncher(['a/launcher.js'])).toThrow('found 0')
  })

  test('reads the verdict from the first marker line in mixed output', () => {
    expect(smokeVerdict(`noise\r\n[bun] ${SMOKE_RESULT_PREFIX}pass {"a":1}\nmore`)).toBe('pass')
    expect(smokeVerdict(`${SMOKE_RESULT_PREFIX}timeout`)).toBe('timeout')
    expect(smokeVerdict('no marker')).toBeUndefined()
  })

  test('binds hosted Mac installer handoff to the exact copied bundle and fresh receipt', () => {
    const root = mkdtempSync(join(tmpdir(), 'hosted handoff-'))
    try {
      const home = join(root, 'home')
      const bundle = join(root, 'Cortana.app')
      const macos = join(bundle, 'Contents', 'MacOS')
      mkdirSync(home)
      mkdirSync(macos, { recursive: true })
      const launcher = join(macos, 'launcher')
      writeFileSync(launcher, 'original installer bytes')
      const handoff = hostedMacInstallerHandoff(home, bundle)

      expect(handoff.env.CORTANA_SMOKE_INSTALLER_BUNDLE).toBe(bundle)
      // The extractor otherwise waits for a Close click after installing and never exits.
      expect(handoff.env.ELECTROBUN_INSTALLER_UI_AUTOCLOSE).toBe('1')
      expect(handoff.env.CORTANA_SMOKE_INSTALLER_EXIT).toBe(join(home, 'installed-launch-exit'))
      expect(readFileSync(handoff.env.CORTANA_SMOKE_ORIGINAL_EXTRACTOR, 'utf8')).toBe(
        'original installer bytes'
      )
      const script = readFileSync(handoff.open, 'utf8')
      expect(script).toContain('[ "$2" = "$CORTANA_SMOKE_INSTALLER_BUNDLE" ]')
      expect(script).toContain('! -L launcher')
      expect(script.indexOf('unset ELECTROBUN_INSTALLER_UI_AUTOCLOSE')).toBeGreaterThan(0)
      expect(script.indexOf('unset ELECTROBUN_INSTALLER_UI_AUTOCLOSE')).toBeLessThan(
        script.indexOf('./launcher || code=$?')
      )
      expect(script).toContain('/usr/bin/cmp -s "$CORTANA_SMOKE_ORIGINAL_EXTRACTOR" launcher')
      expect(script).toContain('./launcher || code=$?')
      expect(script).toContain('> "$CORTANA_SMOKE_INSTALLER_EXIT"')
    } finally {
      rmSync(root, { recursive: true, force: true })
    }
  })

  test('bounds the timeout argument', () => {
    expect(parseSmokeOptions([])).toEqual({ environment: 'dev', timeoutMs: 180_000 })
    expect(parseSmokeOptions(['--timeout-ms=5000']).timeoutMs).toBe(5000)
    expect(() => parseSmokeOptions(['--timeout-ms=10'])).toThrow()
    expect(() => parseSmokeOptions(['--other'])).toThrow()
  })
})
