import { expect, test } from 'bun:test'
import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { chmodSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { buildDesktop, verifyPackagedVoiceHelpers } from '../scripts/build-desktop'

const base = { appName: 'Cortana', appRoot: '/synthetic/app', env: { CI: 'true' } }

test('stable Windows builds use the patched installer with the app and process environment', async () => {
  const calls: unknown[] = []
  const result = await buildDesktop(
    { ...base, environment: 'stable', platform: 'win32', arch: 'x64' },
    {
      runElectrobunBuild: async () => {
        throw new Error('generic builder must not run')
      },
      buildPatchedWindowsInstaller: async (options) => {
        calls.push(options)
        return '/synthetic/app/artifacts/win-x64-Cortana-Setup.zip'
      },
    }
  )
  expect(calls).toMatchObject([{ ...base, appRoot: base.appRoot, platform: 'win32', arch: 'x64' }])
  expect(result).toBe('/synthetic/app/artifacts/win-x64-Cortana-Setup.zip')
})

for (const [platform, arch, environment] of [
  ['win32', 'x64', 'dev'],
  ['darwin', 'arm64', 'stable'],
  ['linux', 'x64', 'stable'],
] as const) {
  test(`${platform} ${environment} retains the generic builder`, async () => {
    const calls: unknown[] = []
    await buildDesktop(
      { ...base, platform, arch, environment },
      {
        runElectrobunBuild: async (options) => {
          calls.push(options)
          return {}
        },
        buildPatchedWindowsInstaller: async () => {
          throw new Error('Windows installer must not run')
        },
      }
    )
    expect(calls).toEqual([
      { appName: base.appName, cwd: base.appRoot, env: base.env, platform, arch, environment },
    ])
  })
}

test('Windows installer builds retain the POSIX launch-lease opt-in guard', async () => {
  let invoked = false
  await expect(
    buildDesktop(
      {
        ...base,
        environment: 'stable',
        platform: 'win32',
        arch: 'x64',
        env: { CI: 'true', ADEA_ENABLE_POSIX_LAUNCH_LEASE: '1' },
      },
      {
        buildPatchedWindowsInstaller: async () => {
          invoked = true
          return 'unexpected'
        },
      }
    )
  ).rejects.toThrow('POSIX launch lease')
  expect(invoked).toBe(false)
})

test('patched installer failures fail the build without falling back', async () => {
  let genericInvoked = false
  await expect(
    buildDesktop(
      { ...base, environment: 'stable', platform: 'win32', arch: 'x64' },
      {
        runElectrobunBuild: async () => {
          genericInvoked = true
          return {}
        },
        buildPatchedWindowsInstaller: async () => {
          throw new Error('installer integrity failed')
        },
      }
    )
  ).rejects.toThrow('installer integrity failed')
  expect(genericInvoked).toBe(false)
})

test('a stable macOS build gates on the packaged Voice helpers', () => {
  const calls: unknown[] = []
  const dir = verifyPackagedVoiceHelpers(
    { ...base, environment: 'stable', platform: 'darwin', arch: 'arm64' },
    (options) => {
      calls.push(options)
      return 1
    }
  )
  expect(dir).toBe('/synthetic/app/artifacts/stable-macos-arm64-Cortana.app.tar.zst')
  expect(calls).toEqual([
    { appRoot: base.appRoot, archive: dir, appName: 'Cortana', target: 'macos-arm64' },
  ])
})

test('the Voice gate fails the build when the packaged helpers differ from the lock', () => {
  expect(() =>
    verifyPackagedVoiceHelpers(
      { ...base, environment: 'stable', platform: 'darwin', arch: 'arm64' },
      () => {
        throw new Error('voice helper digest mismatch')
      }
    )
  ).toThrow('voice helper digest mismatch')
})

for (const [platform, environment] of [
  ['darwin', 'dev'],
  ['linux', 'stable'],
  ['win32', 'stable'],
] as const) {
  test(`${platform} ${environment} builds ship no Voice helpers to gate`, () => {
    expect(
      verifyPackagedVoiceHelpers({ ...base, environment, platform, arch: 'x64' }, () => {
        throw new Error('gate must not run')
      })
    ).toBeUndefined()
  })
}

const sha256 = (data: string) => createHash('sha256').update(data).digest('hex')

/** A built Cortana app archive whose voice-helpers hold a stand-in helper the lock pins. */
function packagedApp(options: { link?: boolean } = {}) {
  const appRoot = mkdtempSync(join(tmpdir(), 'cortana-voice-gate-'))
  const helper = `#!/bin/sh\necho '{"event":"version","wire":1,"contract":"1.0","contractMajor":1,"release":"1.2.3"}'\n`
  writeFileSync(
    join(appRoot, 'voice-helpers.lock.json'),
    JSON.stringify({
      schema: 1,
      version: '1.2.3',
      base: 'https://adea.dev/releases/voice/',
      helpers: {
        'adea-voice-helper': {
          'macos-arm64': {
            file: 'adea-voice-helper-1.2.3-macos-arm64.tar.gz',
            sha256: 'a'.repeat(64),
            executableSha256: sha256(helper),
          },
        },
      },
    })
  )
  const helpers = join(
    appRoot,
    'stage',
    'Cortana.app',
    'Contents',
    'Resources',
    'app',
    'voice-helpers'
  )
  mkdirSync(helpers, { recursive: true })
  writeFileSync(join(helpers, 'adea-voice-helper'), helper)
  chmodSync(join(helpers, 'adea-voice-helper'), 0o755)
  writeFileSync(
    join(helpers, 'voice-helpers.json'),
    JSON.stringify({
      schema: 1,
      version: '1.2.3',
      target: 'macos-arm64',
      helpers: {
        'adea-voice-helper': { sha256: 'a'.repeat(64), executableSha256: sha256(helper) },
      },
    })
  )
  if (options.link) {
    mkdirSync(join(helpers, 'Frameworks'))
    symlinkSync('A', join(helpers, 'Frameworks', 'Current'))
  }
  mkdirSync(join(appRoot, 'artifacts'))
  const archive = join(appRoot, 'artifacts', 'stable-macos-arm64-Cortana.app.tar.zst')
  expect(
    spawnSync('tar', ['--zstd', '-cf', archive, '-C', join(appRoot, 'stage'), 'Cortana.app']).status
  ).toBe(0)
  return appRoot
}

/**
 * The framework gate reads the archive with `tar --zstd`, as a macOS release build does. Linux CI
 * images may have no zstd for tar, so the archive tests run only where tar can write one.
 */
function tarWritesZstd(): boolean {
  const directory = mkdtempSync(join(tmpdir(), 'cortana-zstd-probe-'))
  try {
    return (
      spawnSync('tar', ['--zstd', '-cf', join(directory, 'probe.tar.zst'), '-C', directory, '.'])
        .status === 0
    )
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
}
const archiveTest = test.skipIf(!tarWritesZstd())

archiveTest('the Voice gate reads the built app archive with the framework gate', () => {
  const appRoot = packagedApp()
  try {
    expect(
      verifyPackagedVoiceHelpers({
        ...base,
        appRoot,
        environment: 'stable',
        platform: 'darwin',
        arch: 'arm64',
      })
    ).toBe(join(appRoot, 'artifacts', 'stable-macos-arm64-Cortana.app.tar.zst'))
  } finally {
    rmSync(appRoot, { recursive: true, force: true })
  }
})

archiveTest('the Voice gate refuses an archive that packages symlinks among the helpers', () => {
  const appRoot = packagedApp({ link: true })
  try {
    expect(() =>
      verifyPackagedVoiceHelpers({
        ...base,
        appRoot,
        environment: 'stable',
        platform: 'darwin',
        arch: 'arm64',
      })
    ).toThrow('symlinks')
  } finally {
    rmSync(appRoot, { recursive: true, force: true })
  }
})
