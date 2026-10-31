import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import {
  SIGNING_KEY_CONFIG,
  addonAssetNames,
  assertSigningConfigured,
  stageAddon,
} from './sign-addon-manifest.mjs'

const immutable = 'public, max-age=31536000, immutable'
const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex')
const document = (key) => ({ key, size: 2, sha256: 'x', contentType: 'application/json' })
const refuse = () => {
  throw new Error('signing the add-on manifest failed')
}

function fixture(t, publicKey = 'AAAA') {
  const root = mkdtempSync(join(tmpdir(), 'addon-release-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const app = join(root, 'apps/desktop-electrobun')
  mkdirSync(join(app, 'build/sidecars'), { recursive: true })
  mkdirSync(join(root, 'packaging/app-library'), { recursive: true })
  writeFileSync(
    join(app, 'release-config.json'),
    JSON.stringify({ releaseFeed: { base: 'https://adea.dev/releases/', app: 'cortana' } })
  )
  writeFileSync(
    join(root, SIGNING_KEY_CONFIG),
    JSON.stringify({ key_id: 'cortana-addon-2026', public_key: publicKey })
  )
  writeFileSync(join(app, 'build/sidecars/cortana'), 'cortana runtime')
  const out = join(root, 'out')
  mkdirSync(join(out, 'cortana/v1.2.0'), { recursive: true })
  writeFileSync(
    join(out, 'upload-plan.json'),
    JSON.stringify({
      schema: 1,
      base: 'https://adea.dev/releases/',
      objects: [
        { ...document('cortana/v1.2.0/Cortana-v1.2.0-linux-x64.tar.zst'), cacheControl: immutable },
        { ...document('cortana/v1.2.0/release.json'), cacheControl: 'no-cache' },
        { ...document('cortana/index.json'), cacheControl: 'no-cache' },
      ],
    })
  )
  return { root, out }
}

test('add-on asset names follow the release tag and platform', () => {
  assert.deepEqual(addonAssetNames('v1.2.0', 'linux-x64'), {
    artifact: 'cortana-addon-v1.2.0-linux-x64',
    manifest: 'cortana-addon-v1.2.0-linux-x64.addon.json',
  })
  assert.equal(
    addonAssetNames('v1.3.0-dev.4', 'windows-x64').artifact,
    'cortana-addon-v1.3.0-dev.4-windows-x64.exe'
  )
  assert.throws(() => addonAssetNames('1.2.0', 'linux-x64'), /invalid release tag/)
  assert.throws(() => addonAssetNames('v1.2.0', 'linux-arm64'), /invalid release platform/)
})

test('signing refuses without a published public key or the private key', (t) => {
  const unset = fixture(t, '')
  assert.throws(
    () => assertSigningConfigured(unset.root, { CORTANA_ADDON_SIGNING_KEY: 'pem' }),
    /has no public key for cortana-addon-2026/
  )
  const { root } = fixture(t)
  assert.throws(() => assertSigningConfigured(root, {}), /CORTANA_ADDON_SIGNING_KEY is not set/)
  assertSigningConfigured(root, { CORTANA_ADDON_SIGNING_KEY: 'pem' })
})

test('the artifact and its signed manifest upload after the assets and before release.json', (t) => {
  const { root, out } = fixture(t)
  const calls = []
  const objects = stageAddon({
    root,
    tag: 'v1.2.0',
    platform: 'linux-x64',
    out,
    sign: (signRoot, artifact, version, manifest) => {
      calls.push({ signRoot, artifact, version, manifest })
      writeFileSync(manifest, '{"signed":true}\n')
    },
  })
  const artifact = join(out, 'cortana/v1.2.0/cortana-addon-v1.2.0-linux-x64')
  assert.deepEqual(calls, [
    { signRoot: root, artifact, version: '1.2.0', manifest: `${artifact}.addon.json` },
  ])
  assert.deepEqual(objects, [
    {
      key: 'cortana/v1.2.0/cortana-addon-v1.2.0-linux-x64',
      size: 15,
      sha256: sha256('cortana runtime'),
      contentType: 'application/octet-stream',
      cacheControl: immutable,
    },
    {
      key: 'cortana/v1.2.0/cortana-addon-v1.2.0-linux-x64.addon.json',
      size: 16,
      sha256: sha256('{"signed":true}\n'),
      contentType: 'application/json',
      cacheControl: immutable,
    },
  ])
  const plan = JSON.parse(readFileSync(join(out, 'upload-plan.json'), 'utf8'))
  assert.deepEqual(
    plan.objects.map((object) => object.key),
    [
      'cortana/v1.2.0/Cortana-v1.2.0-linux-x64.tar.zst',
      'cortana/v1.2.0/cortana-addon-v1.2.0-linux-x64',
      'cortana/v1.2.0/cortana-addon-v1.2.0-linux-x64.addon.json',
      'cortana/v1.2.0/release.json',
      'cortana/index.json',
    ]
  )
})

test('a failed signature leaves the upload plan unchanged and a staged artifact is never replaced', (t) => {
  const { root, out } = fixture(t)
  const before = readFileSync(join(out, 'upload-plan.json'), 'utf8')
  assert.throws(
    () => stageAddon({ root, tag: 'v1.2.0', platform: 'linux-x64', out, sign: refuse }),
    /signing the add-on manifest failed/
  )
  assert.equal(readFileSync(join(out, 'upload-plan.json'), 'utf8'), before)
  assert.throws(
    () => stageAddon({ root, tag: 'v1.2.0', platform: 'linux-x64', out, sign: () => {} }),
    /EEXIST/
  )
})
