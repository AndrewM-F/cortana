import { expect, test } from 'bun:test'
import { discoveryNames, updateTrust } from '@adea-ai/app-framework/desktop-updater'
import { parseReleaseConfig } from '@adea-ai/app-framework/release-config'
import releaseConfig from '../release-config.json' with { type: 'json' }
import { PACKAGED_IDENTITY, RELEASE_REPOSITORY, appConfig } from '../src/app-config'
import { BRIDGE_NAME, CLI_NAME } from '../src/bun/bridge'

// Cortana's identity on the framework desktop updater; the updater itself is
// tested by the framework.

test('release-config.json matches the app and declares both sidecars', () => {
  const parsed = parseReleaseConfig(releaseConfig)
  expect(releaseConfig.appName).toBe(appConfig.name)
  expect(releaseConfig.appId).toBe(appConfig.identifier)
  expect(new Set(parsed.sidecars)).toEqual(new Set([BRIDGE_NAME, CLI_NAME]))
  expect(parsed.releasePleaseManifestPath).toBe('apps/web/package.json')
})

test('daily and stable discover the descriptors release-config.json signs; there is no dev channel', () => {
  for (const platform of ['macos-arm64', 'windows-x64', 'linux-x64'] as const) {
    const names = discoveryNames(platform)
    expect(releaseConfig.stableDiscoveryAssets).toContain(names.stable)
    expect(releaseConfig.dailyDiscoveryAssets).toContain(names['pre-release'])
    const descriptors = releaseConfig.descriptors as Record<string, { channel: string }>
    expect(descriptors[names.stable]?.channel).toBe('stable')
    expect(descriptors[names['pre-release']]?.channel).toBe('daily')
    // Releases are daily and stable only: the developer app replaces the dev channel.
    expect(new Set(Object.keys(names))).toEqual(new Set(['pre-release', 'stable']))
    expect(Object.values(descriptors).map((descriptor) => descriptor.channel)).not.toContain('dev')
  }
})

test('trust binds Cortana releases to the configured keys and release feed', () => {
  const identity = {
    appId: releaseConfig.appId,
    repository: RELEASE_REPOSITORY,
    feed: `${releaseConfig.releaseFeed.base}${releaseConfig.releaseFeed.app}/`,
    keys: releaseConfig.releaseSigningKeys,
  }
  const trust = updateTrust('windows-x64', identity)
  expect(trust).toMatchObject({
    appId: 'ai.cortana.desktop.electrobun',
    repository: 'adea-ai/cortana',
    feed: 'https://adea.dev/releases/cortana/',
    platform: 'win32',
    arch: 'x64',
  })
  expect([...trust!.keys]).toEqual(Object.entries(releaseConfig.releaseSigningKeys))
})

test('the bundled release config carries the identity packaged startup checks', () => {
  // Packaged update startup reads the bundled release-config.json and requires these to match.
  expect(releaseConfig.repository).toBe(RELEASE_REPOSITORY)
  expect(releaseConfig.releaseFeed.app).toBe(PACKAGED_IDENTITY.slug)
  expect(releaseConfig.appId).toBe(PACKAGED_IDENTITY.identifier)
  expect(releaseConfig.appName).toBe(PACKAGED_IDENTITY.name)
})
