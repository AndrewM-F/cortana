import { expect, test } from 'bun:test'
import release from '../release-config.json'
import packages from '../release-policy/package-channels.json'

type Check = { platform: string; format: string; assets: string[]; windowsClient?: string }
const { expandedDesktopDailyProfile, planDailyReleaseMatrix } =
  require('@adea-ai/app-framework-release-tools') as {
    expandedDesktopDailyProfile: string
    planDailyReleaseMatrix(config: unknown, tag: string): { appId: string; checks: Check[] }
  }

test('Cortana declares all seven public downloads in the shared desktop-v2 profile', () => {
  const tag = 'v1.2.3'
  const [zip, archive] = release.platforms['windows-x64']
  const exe = packages.channels.winget.artifact
  expect(zip).toEndWith('-Setup.zip')
  expect(exe).toBe(zip.replace(/\.zip$/, '.exe'))
  expect(expandedDesktopDailyProfile).toBe('desktop-v2')

  // Plan the public EXE in memory. The packaged updater still needs its ZIP and archive pair.
  const matrix = planDailyReleaseMatrix(
    {
      ...release,
      dailyReleaseProfile: expandedDesktopDailyProfile,
      platforms: { ...release.platforms, 'windows-x64': [exe, archive] },
    },
    tag
  )
  expect(matrix.appId).toBe(packages.appId)
  expect(
    matrix.checks
      .filter((c) => c.format === 'windows-setup')
      .map((c) => c.windowsClient)
      .toSorted()
  ).toEqual(['10', '11'])

  // Windows 10 and 11 qualify the same installer. Portable archives are separate.
  const downloads = new Set(
    matrix.checks
      .filter((c) => ['dmg', 'windows-setup', 'deb', 'appimage'].includes(c.format))
      .map((c) => c.platform + '/' + c.assets[0]!.replace(tag, '{tag}'))
  )
  expect(downloads.size).toBe(7)
  expect([...downloads].toSorted()).toEqual(
    packages.downloads.map((d) => d.platform + '/' + d.artifact).toSorted()
  )
  expect(packages.downloads.map((d) => d.artifact).toSorted()).toEqual(
    release.dailyRequiredDownloadAssets.toSorted()
  )
})
