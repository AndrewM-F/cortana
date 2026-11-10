import { expect, test } from 'bun:test'
import { discoveryNames, updateTrust } from '@adea-ai/app-framework/desktop-updater'
import { parseReleaseConfig } from '@adea-ai/app-framework/release-config'
import { parsePackagedReleaseConfig } from '@adea-ai/app-framework/packaged-release-config'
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

test('each channel discovers the descriptor release-config.json signs for the platform', () => {
  for (const platform of ['macos-arm64', 'windows-x64', 'linux-x64'] as const) {
    const names = discoveryNames(platform)
    expect(releaseConfig.stableDiscoveryAssets).toContain(names.stable)
    expect(releaseConfig.dailyDiscoveryAssets).toContain(names['pre-release'])
    expect(releaseConfig.devDiscoveryAssets).toContain(names.dev)
    const descriptors = releaseConfig.descriptors as Record<string, { channel: string }>
    expect(descriptors[names.stable]?.channel).toBe('stable')
    expect(descriptors[names['pre-release']]?.channel).toBe('daily')
    expect(descriptors[names.dev]?.channel).toBe('dev')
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

test('the bundled release config passes the packaged startup identity check', () => {
  // Launch-gate recovery reads the bundled release-config.json under this identity.
  const packaged = parsePackagedReleaseConfig(releaseConfig, PACKAGED_IDENTITY)
  expect(packaged.repository).toBe(RELEASE_REPOSITORY)
  expect(packaged.releaseFeed.app).toBe(PACKAGED_IDENTITY.slug)
  expect(packaged.appId).toBe(appConfig.identifier)
})
