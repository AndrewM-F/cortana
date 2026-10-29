import { describe, expect, test } from 'bun:test'
import {
  SMOKE_RESULT_PREFIX,
  createRendererWatch,
  runDesktopSmoke,
  smokeRequested,
} from '../src/bun/smoke'
import { devBuildDirectoryName, findLauncher, parseTimeout, smokeVerdict } from '../scripts/smoke'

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
    expect(devBuildDirectoryName('darwin', 'arm64')).toBe('dev-macos-arm64')
    expect(devBuildDirectoryName('win32', 'x64')).toBe('dev-win-x64')
    expect(devBuildDirectoryName('linux', 'x64')).toBe('dev-linux-x64')
    expect(() => devBuildDirectoryName('freebsd', 'x64')).toThrow()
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

  test('bounds the timeout argument', () => {
    expect(parseTimeout([])).toBe(180_000)
    expect(parseTimeout(['--timeout-ms=5000'])).toBe(5000)
    expect(() => parseTimeout(['--timeout-ms=10'])).toThrow()
    expect(() => parseTimeout(['--other'])).toThrow()
  })
})
