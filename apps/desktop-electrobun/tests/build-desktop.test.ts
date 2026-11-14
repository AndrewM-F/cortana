import { expect, test } from 'bun:test'
import { buildDesktop } from '../scripts/build-desktop'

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
