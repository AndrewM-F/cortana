// Stable metadata is derived from the published, verified Daily, never from a new build.
import { createHash } from 'node:crypto'
import { discoveryPolicies } from '@adea-ai/app-framework/release-config'
import {
  configuredSigningKey,
  signDiscoveryDescriptors,
} from '@adea-ai/app-framework/release-descriptor-staging'
import { verifyReleaseDescriptor } from '@adea-ai/app-framework/signed-release'
import { feed, repository as githubRepository } from './github-installer-plan.mjs'
import { assetNames, platforms } from './hosted-desktop-build.mjs'

const targets = Object.keys(platforms).toSorted()
const hex = /^[a-f0-9]{64}$/
const validTag = /^v(?:0|[1-9][0-9]{0,9})\.(?:0|[1-9][0-9]{0,9})\.(?:0|[1-9][0-9]{0,9})$/
const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex')
const check = (condition, reason) => {
  if (!condition) throw new Error(reason)
}

function plans(config, tag, channel) {
  const rows = discoveryPolicies(config, tag).filter((row) => row.channel === channel)
  check(
    JSON.stringify(rows.map((row) => row.platform).toSorted()) === JSON.stringify(targets) &&
      rows.every((row) => row.name === channel + '-' + row.platform + '.json'),
    'The release configuration does not name the exact five discovery policies'
  )
  return rows
}

export function expectedDailyNames(tag, daily) {
  check(validTag.test(tag ?? ''), 'Invalid Cortana release tag')
  const install = targets.flatMap((platform) => assetNames(tag, platform))
  const runtime = targets.flatMap((platform) => {
    const name = `cortana-addon-${tag}-${platform}${platform === 'windows-x64' ? '.exe' : ''}`
    return [name, name + '.addon.json']
  })
  const names = [...install, ...daily.map(({ name }) => name), ...runtime, 'model-catalog-v1.json']
  check(names.length === 31 && new Set(names).size === 31, 'Unexpected Cortana Daily cohort')
  return names
}

function authorizedAssetRows(release, manifest, tag, required) {
  check(
    release.tag_name === tag &&
      release.draft === false &&
      release.prerelease === true &&
      manifest.tag === tag &&
      manifest.channel === 'daily' &&
      Number.isFinite(Date.parse(release.published_at)) &&
      Date.parse(release.published_at) === Date.parse(manifest.publishedAt) &&
      Array.isArray(release.assets) &&
      Array.isArray(manifest.assets) &&
      release.assets.length === required.length &&
      manifest.assets.length === required.length,
    'GitHub and the versioned Daily manifest do not name the same complete release'
  )
  const expected = new Set(required)
  const rows = new Map()
  for (const asset of release.assets) {
    const { name, size, digest } = asset
    check(
      expected.delete(name) &&
        asset.state === 'uploaded' &&
        Number.isSafeInteger(size) &&
        size > 0 &&
        size < 2 ** 31 &&
        typeof digest === 'string' &&
        digest.startsWith('sha256:') &&
        hex.test(digest.slice(7)) &&
        asset.browser_download_url ===
          `https://github.com/${githubRepository}/releases/download/${tag}/${name}`,
      'Unexpected GitHub Daily asset or download identity'
    )
    rows.set(name, { name, size, digest })
  }
  const manifestNames = new Set(rows.keys())
  for (const { name, size, sha256: digest } of manifest.assets) {
    const row = rows.get(name)
    check(
      manifestNames.delete(name) && row.size === size && row.digest === 'sha256:' + digest,
      'The versioned Daily manifest disagrees with GitHub'
    )
  }
  return rows
}

export function verifyStableSource({ config, identity, release, manifest, dailyBytes }) {
  const { tag, sourceSha, workflowSha, runId, runAttempt } = identity
  check(
    validTag.test(tag ?? '') &&
      /^[a-f0-9]{40}$/.test(sourceSha ?? '') &&
      workflowSha === sourceSha &&
      /^[1-9][0-9]{0,19}$/.test(runId ?? '') &&
      runAttempt === 1,
    'Invalid protected Cortana Daily identity'
  )
  const daily = plans(config, tag, 'daily')
  const stable = plans(config, tag, 'stable')
  const cohort = authorizedAssetRows(release, manifest, tag, expectedDailyNames(tag, daily))
  const keys = new Map(Object.entries(config.releaseSigningKeys))
  check(
    keys.size === 1 && dailyBytes instanceof Map && dailyBytes.size === targets.length,
    'Requires the configured signing key and the five original Daily envelopes'
  )
  for (const policy of daily) {
    const peer = stable.find((row) => row.platform === policy.platform)
    check(
      peer?.payload === policy.payload &&
        peer.appId === policy.appId &&
        peer.os === policy.os &&
        peer.arch === policy.arch,
      'Stable changes the original update payload'
    )
    const bytes = dailyBytes.get(policy.name)
    const row = cohort.get(policy.name)
    check(
      bytes instanceof Uint8Array &&
        bytes.byteLength <= 16 * 1024 &&
        bytes.byteLength === row.size &&
        'sha256:' + sha256(bytes) === row.digest,
      'Daily envelope bytes do not match the exact release'
    )
    const trust = {
      feed,
      keys,
      appId: policy.appId,
      repository: config.repository,
      channel: 'daily',
      platform: policy.os,
      arch: policy.arch,
    }
    const signed = verifyReleaseDescriptor(JSON.parse(Buffer.from(bytes).toString('utf8')), trust)
    const descriptor = signed.descriptor
    const asset = cohort.get(policy.payload)
    check(
      signed.ok &&
        descriptor.tag === tag &&
        descriptor.sourceSha === sourceSha &&
        descriptor.workflowSha === workflowSha &&
        descriptor.runId === runId &&
        descriptor.runAttempt === runAttempt &&
        descriptor.asset.name === policy.payload &&
        asset?.size === descriptor.asset.size &&
        asset.digest === 'sha256:' + descriptor.asset.sha256,
      'Daily signature, protected build identity or archive mismatch'
    )
  }
  return { stable, assets: [...cohort.values()] }
}

export function prepareStableDescriptors({
  config,
  identity,
  release,
  manifest,
  dailyBytes,
  privateKey,
}) {
  const { stable, assets } = verifyStableSource({ config, identity, release, manifest, dailyBytes })
  const [keyId] = Object.keys(config.releaseSigningKeys)
  return signDiscoveryDescriptors({
    policies: stable,
    assets,
    identity,
    repository: config.repository,
    feed,
    keyId,
    publicKey: configuredSigningKey(config, keyId, privateKey),
    privateKey,
  })
}
