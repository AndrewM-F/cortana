import { createHash, generateKeyPairSync } from 'node:crypto'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { discoveryPolicies } from '@adea-ai/app-framework/release-config'
import { signDiscoveryDescriptors } from '@adea-ai/app-framework/release-descriptor-staging'
import { verifyReleaseDescriptor } from '@adea-ai/app-framework/signed-release'
import { feed, repository as githubRepository } from './github-installer-plan.mjs'
import {
  expectedDailyNames,
  prepareStableDescriptors,
  verifyStableSource,
} from './stable-descriptor-source.mjs'

const sha256 = (value) => createHash('sha256').update(value).digest('hex')
const identity = {
  tag: 'v0.95.15',
  sourceSha: 'a'.repeat(40),
  workflowSha: 'a'.repeat(40),
  runId: '91',
  runAttempt: 1,
}
const keyId = 'fixture-key'

function fixture() {
  const { privateKey, publicKey } = generateKeyPairSync('ed25519')
  const publicRaw = publicKey
    .export({ type: 'spki', format: 'der' })
    .subarray(-32)
    .toString('base64')
  const config = JSON.parse(
    readFileSync(new URL('../../apps/desktop-electrobun/release-config.json', import.meta.url))
  )
  config.releaseSigningKeys = { [keyId]: publicRaw }
  const daily = discoveryPolicies(config, identity.tag).filter((row) => row.channel === 'daily')
  const manifest = {
    tag: identity.tag,
    channel: 'daily',
    publishedAt: '2026-12-13T21:47:49Z',
    assets: expectedDailyNames(identity.tag, daily).map((name) => ({
      name,
      size: 17,
      sha256: sha256(name),
    })),
  }
  const signed = signDiscoveryDescriptors({
    policies: daily,
    assets: manifest.assets.map((a) => ({ ...a, digest: 'sha256:' + a.sha256 })),
    identity,
    repository: config.repository,
    feed,
    keyId,
    privateKey,
    publicKey: publicRaw,
  })
  const dailyBytes = new Map(signed.map(({ name, bytes }) => [name, Buffer.from(bytes)]))
  for (const asset of manifest.assets) {
    if (!dailyBytes.has(asset.name)) continue
    const bytes = dailyBytes.get(asset.name)
    asset.size = bytes.byteLength
    asset.sha256 = sha256(bytes)
  }
  const release = {
    tag_name: identity.tag,
    draft: false,
    prerelease: true,
    published_at: manifest.publishedAt,
    assets: manifest.assets.map(({ name, size, sha256: hash }) => ({
      name,
      size,
      digest: 'sha256:' + hash,
      state: 'uploaded',
      browser_download_url: `https://github.com/${githubRepository}/releases/download/${identity.tag}/${name}`,
    })),
  }
  return { config, identity, release, manifest, dailyBytes, privateKey }
}

test('produces five Stable envelopes with the same verified archive, provenance and release tag', () => {
  const input = fixture()
  const outputs = prepareStableDescriptors(input)
  assert.equal(outputs.length, 5)
  assert.equal(input.release.assets.length, 31)
  for (const { name, bytes } of outputs) {
    const value = JSON.parse(bytes)
    const { descriptor } = value
    const daily = JSON.parse(input.dailyBytes.get(name.replace('stable-', 'daily-'))).descriptor
    assert.deepEqual(descriptor, { ...daily, channel: 'stable' })
    assert.equal(
      verifyReleaseDescriptor(value, {
        appId: descriptor.appId,
        repository: descriptor.repository,
        channel: 'stable',
        platform: descriptor.platform,
        arch: descriptor.arch,
        feed,
        keys: new Map(Object.entries(input.config.releaseSigningKeys)),
      }).ok,
      true
    )
  }
})

test('requires all names, exact GitHub digests and the original versioned release', () => {
  for (const change of [
    (f) => f.release.assets.pop(),
    (f) => (f.release.assets[0].digest = 'sha256:' + 'd'.repeat(64)),
    (f) => (f.release.assets[0].browser_download_url = 'https://example.test/untrusted'),
    (f) => (f.manifest.assets[1] = f.manifest.assets[0]),
    (f) => (f.manifest.publishedAt = '2026-12-01T00:00:00Z'),
  ]) {
    const f = fixture()
    change(f)
    assert.throws(() => verifyStableSource(f))
  }
})

test('rejects unsigned or changed envelopes even when the inventory claims their bytes', () => {
  const f = fixture()
  const [name, old] = [...f.dailyBytes][0]
  const changed = JSON.parse(old)
  changed.descriptor.asset.size += 1
  const bytes = Buffer.from(JSON.stringify(changed))
  f.dailyBytes.set(name, bytes)
  const githubAsset = f.release.assets.find((asset) => asset.name === name)
  const manifestAsset = f.manifest.assets.find((asset) => asset.name === name)
  assert.ok(githubAsset && manifestAsset)
  githubAsset.size = bytes.length
  githubAsset.digest = 'sha256:' + sha256(bytes)
  manifestAsset.size = bytes.length
  manifestAsset.sha256 = sha256(bytes)
  assert.throws(() => verifyStableSource(f), /signature|identity/)
})

test('rejects a valid signature from the wrong protected source or a different signing key', () => {
  const f = fixture()
  const changedIdentity = { ...identity, sourceSha: 'b'.repeat(40), workflowSha: 'b'.repeat(40) }
  assert.throws(() => verifyStableSource({ ...f, identity: changedIdentity }), /signature|identity/)
  assert.throws(
    () => prepareStableDescriptors({ ...f, privateKey: generateKeyPairSync('ed25519').privateKey }),
    /Signing key does not match/
  )
})
