import { expect, test } from 'bun:test'
import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import {
  chmodSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs'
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
  // Cortana's Windows uninstall removes its user data: the installer registers --delete-data.
  expect(calls).toMatchObject([
    {
      ...base,
      appRoot: base.appRoot,
      platform: 'win32',
      arch: 'x64',
      uninstall: { deleteUserData: true },
    },
  ])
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
  expect(dir).toBe(join(base.appRoot, 'artifacts', 'stable-macos-arm64-Cortana.app.tar.zst'))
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

for (const [platform, archive, target] of [
  ['linux', 'stable-linux-x64-Cortana.tar.zst', 'linux-x64'],
  ['win32', 'stable-win-x64-Cortana.tar.zst', 'windows-x64'],
] as const) {
  test(`a stable ${platform} build gates on the packaged Voice helpers`, () => {
    const calls: unknown[] = []
    const path = join(base.appRoot, 'artifacts', archive)
    expect(
      verifyPackagedVoiceHelpers(
        { ...base, environment: 'stable', platform, arch: 'x64' },
        (options) => {
          calls.push(options)
          return 1
        }
      )
    ).toBe(path)
    expect(calls).toEqual([{ appRoot: base.appRoot, archive: path, appName: 'Cortana', target }])
  })
}

for (const platform of ['darwin', 'linux', 'win32'] as const) {
  test(`${platform} dev builds have no archive to gate`, () => {
    expect(
      verifyPackagedVoiceHelpers({ ...base, environment: 'dev', platform, arch: 'x64' }, () => {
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
  // Bun writes the zstd layer, as the framework gate reads it, so the host tar needs no zstd.
  const tarball = join(appRoot, 'stage.tar')
  expect(
    spawnSync('tar', ['-cf', tarball, '-C', join(appRoot, 'stage'), 'Cortana.app']).status
  ).toBe(0)
  writeFileSync(
    join(appRoot, 'artifacts', 'stable-macos-arm64-Cortana.app.tar.zst'),
    Bun.zstdCompressSync(readFileSync(tarball))
  )
  return appRoot
}

test('the Voice gate reads the built app archive with the framework gate', () => {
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

test('the Voice gate refuses an archive that packages symlinks among the helpers', () => {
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

/** A built Linux archive, with the lock pinning a helper for `pinned`. */
function linuxApp(options: { pinned: string; helper?: string | null }) {
  const appRoot = mkdtempSync(join(tmpdir(), 'cortana-voice-gate-'))
  const pinnedHelper = `#!/bin/sh\necho '{"event":"version","wire":1,"contract":"1.0","contractMajor":1,"release":"1.2.3"}'\n`
  const digests = { sha256: 'a'.repeat(64), executableSha256: sha256(pinnedHelper) }
  const file = `adea-transcribe-helper-1.2.3-${options.pinned}.tar.gz`
  writeFileSync(
    join(appRoot, 'voice-helpers.lock.json'),
    JSON.stringify({
      schema: 1,
      version: '1.2.3',
      base: 'https://adea.dev/releases/voice/',
      helpers: { 'adea-transcribe-helper': { [options.pinned]: { file, ...digests } } },
    })
  )
  const helpers = join(appRoot, 'stage', 'Cortana', 'Resources', 'app', 'voice-helpers')
  mkdirSync(helpers, { recursive: true })
  const helper = options.helper === undefined ? pinnedHelper : options.helper
  if (helper !== null) {
    writeFileSync(join(helpers, 'adea-transcribe-helper'), helper)
    chmodSync(join(helpers, 'adea-transcribe-helper'), 0o755)
    writeFileSync(
      join(helpers, 'voice-helpers.json'),
      JSON.stringify({
        schema: 1,
        version: '1.2.3',
        target: 'linux-x64',
        helpers: { 'adea-transcribe-helper': digests },
      })
    )
  }
  mkdirSync(join(appRoot, 'artifacts'))
  const tarball = join(appRoot, 'stage.tar')
  expect(spawnSync('tar', ['-cf', tarball, '-C', join(appRoot, 'stage'), 'Cortana']).status).toBe(0)
  const archive = join(appRoot, 'artifacts', 'stable-linux-x64-Cortana.tar.zst')
  writeFileSync(archive, Bun.zstdCompressSync(readFileSync(tarball)))
  return { appRoot, archive }
}

for (const [name, options, refusal] of [
  ['accepts the pinned helpers', { pinned: 'linux-x64' }, undefined],
  ['refuses another helper', { pinned: 'linux-x64', helper: 'other' }, 'adea-transcribe-helper'],
  ['refuses missing helpers', { pinned: 'linux-x64', helper: null }, 'no voice helpers'],
  ['accepts none where none is pinned', { pinned: 'windows-x64', helper: null }, undefined],
  ['refuses helpers nothing pins', { pinned: 'windows-x64' }, 'not pinned for linux-x64'],
] as const) {
  test(`the Linux Voice gate ${name}`, () => {
    const { appRoot, archive } = linuxApp(options)
    const run = () =>
      verifyPackagedVoiceHelpers({
        ...base,
        appRoot,
        environment: 'stable',
        platform: 'linux',
        arch: 'x64',
      })
    try {
      if (refusal) expect(run).toThrow(refusal)
      else expect(run()).toBe(archive)
    } finally {
      rmSync(appRoot, { recursive: true, force: true })
    }
  })
}
