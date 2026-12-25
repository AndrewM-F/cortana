import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { zstdCompressSync } from 'node:zlib'
import {
  SIGNING_KEY_CONFIG,
  addonAssetNames,
  assertAddonSigningConfiguredEffect,
  stageAddonManifestEffect,
  tarEntries,
} from './sign-addon-manifest.ts'
import { hostSync, runHostOperation } from '../../tools/host/operation-effect.ts'

const assertSigningConfigured = (root, env) =>
  runHostOperation(assertAddonSigningConfiguredEffect(root, env))
/** Stage with a synchronous fake in place of the cargo signer. */
const stageAddon = ({ sign, ...options }) =>
  runHostOperation(
    stageAddonManifestEffect({ ...options, signEffect: (...args) => hostSync(() => sign(...args)) })
  )

/** A minimal ustar archive of `[name, contents]` files; names over 100 bytes use a pax header. */
function tar(files) {
  const blocks = []
  const entry = (name, body, type) => {
    const header = Buffer.alloc(512)
    header.write(name.slice(0, 100), 0)
    header.write('0000644\0', 100)
    header.write(`${body.length.toString(8).padStart(11, '0')}\0`, 124)
    header.write(type, 156)
    header.write('ustar\0', 257)
    blocks.push(header, body, Buffer.alloc((512 - (body.length % 512)) % 512))
  }
  for (const [name, contents] of files) {
    const body = Buffer.from(contents)
    if (name.length > 100) {
      const record = ` path=${name}\n`
      let length = record.length
      length += String(length + String(length).length).length
      entry('PaxHeader', Buffer.from(`${length}${record}`), 'x')
    }
    entry(name, body, '0')
  }
  blocks.push(Buffer.alloc(1024))
  return Buffer.concat(blocks)
}
const appArchive = (runtime) =>
  zstdCompressSync(
    tar([
      ['Cortana/Resources/version.json', '{}'],
      ['Cortana/Resources/app/sidecars/cortana-desktop-bridge', 'bridge'],
      ['Cortana/Resources/app/sidecars/cortana', runtime],
    ])
  )

const immutable = 'public, max-age=31536000, immutable'
const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex')
const document = (key) => ({ key, size: 2, sha256: 'x', contentType: 'application/json' })
const archive = { name: 'Cortana-v1.2.0-linux-x64.tar.zst', size: 2, sha256: 'x' }
const signed = (_root, _artifact, _version, manifest) =>
  writeFileSync(manifest, '{"signed":true}\n')
const releaseDocument = (tag, channel) =>
  `${JSON.stringify({ tag, channel, publishedAt: '2026-11-01T00:00:00.000Z', assets: [archive] }, null, 2)}\n`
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
  mkdirSync(join(out, 'cortana/channels'), { recursive: true })
  writeFileSync(
    join(out, 'cortana/v1.2.0/Cortana-v1.2.0-linux-x64.tar.zst'),
    appArchive('cortana runtime')
  )
  writeFileSync(join(out, 'cortana/v1.2.0/release.json'), releaseDocument('v1.2.0', 'daily'))
  writeFileSync(join(out, 'cortana/channels/daily.json'), releaseDocument('v1.2.0', 'daily'))
  writeFileSync(join(out, 'cortana/channels/dev.json'), releaseDocument('v1.3.0-dev.1', 'dev'))
  writeFileSync(
    join(out, 'upload-plan.json'),
    JSON.stringify({
      schema: 1,
      base: 'https://adea.dev/releases/',
      objects: [
        { ...document('cortana/v1.2.0/Cortana-v1.2.0-linux-x64.tar.zst'), cacheControl: immutable },
        { ...document('cortana/v1.2.0/release.json'), cacheControl: 'no-cache' },
        { ...document('cortana/index.json'), cacheControl: 'no-cache' },
        { ...document('cortana/channels/daily.json'), cacheControl: 'no-cache' },
        { ...document('cortana/channels/dev.json'), cacheControl: 'no-cache' },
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

test('signing refuses without a published public key or the private key', async (t) => {
  const unset = fixture(t, '')
  await assert.rejects(
    () => assertSigningConfigured(unset.root, { CORTANA_ADDON_SIGNING_KEY: 'pem' }),
    /has no public key for cortana-addon-2026/
  )
  const { root } = fixture(t)
  await assert.rejects(
    () => assertSigningConfigured(root, {}),
    /CORTANA_ADDON_SIGNING_KEY is not set/
  )
  await assertSigningConfigured(root, { CORTANA_ADDON_SIGNING_KEY: 'pem' })
})

test('the artifact and its signed manifest upload after the assets and before release.json', async (t) => {
  const { root, out } = fixture(t)
  const calls = []
  const objects = await stageAddon({
    root,
    tag: 'v1.2.0',
    platform: 'linux-x64',
    out,
    sign: (signRoot, artifact, version, manifest) => {
      calls.push({ signRoot, version, bytes: readFileSync(artifact, 'utf8') })
      assert.equal(manifest, `${artifact}.addon.json`)
      writeFileSync(manifest, '{"signed":true}\n')
    },
  })
  assert.deepEqual(calls, [{ signRoot: root, version: '1.2.0', bytes: 'cortana runtime' }])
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
      'cortana/channels/daily.json',
      'cortana/channels/dev.json',
    ]
  )
})

test('release.json and the channel pointers for the tag list the add-on assets', async (t) => {
  const { root, out } = fixture(t)
  const devBefore = readFileSync(join(out, 'cortana/channels/dev.json'), 'utf8')
  await stageAddon({ root, tag: 'v1.2.0', platform: 'linux-x64', out, sign: signed })
  const plan = JSON.parse(readFileSync(join(out, 'upload-plan.json'), 'utf8'))
  const expected = [
    archive,
    { name: 'cortana-addon-v1.2.0-linux-x64', size: 15, sha256: sha256('cortana runtime') },
    {
      name: 'cortana-addon-v1.2.0-linux-x64.addon.json',
      size: 16,
      sha256: sha256('{"signed":true}\n'),
    },
  ]
  for (const key of ['cortana/v1.2.0/release.json', 'cortana/channels/daily.json']) {
    const bytes = readFileSync(join(out, key))
    assert.deepEqual(JSON.parse(bytes).assets, expected)
    assert.match(bytes.toString(), /\n {6}"name": "cortana-addon-v1\.2\.0-linux-x64",\n/)
    const object = plan.objects.find((item) => item.key === key)
    assert.equal(object.size, bytes.length)
    assert.equal(object.sha256, sha256(bytes))
  }
  assert.equal(readFileSync(join(out, 'cortana/channels/dev.json'), 'utf8'), devBefore)
  assert.equal(plan.objects.find((item) => item.key === 'cortana/channels/dev.json').sha256, 'x')
})

test('an add-on asset the feed already lists with other bytes is refused', async (t) => {
  const { root, out } = fixture(t)
  const path = join(out, 'cortana/v1.2.0/release.json')
  const release = JSON.parse(readFileSync(path, 'utf8'))
  release.assets.push({ name: 'cortana-addon-v1.2.0-linux-x64', size: 15, sha256: 'other' })
  writeFileSync(path, JSON.stringify(release))
  await assert.rejects(
    () => stageAddon({ root, tag: 'v1.2.0', platform: 'linux-x64', out, sign: signed }),
    /immutable asset conflict: cortana-addon-v1\.2\.0-linux-x64/
  )
})

test('a failed signature leaves the upload plan unchanged and a staged artifact is never replaced', async (t) => {
  const { root, out } = fixture(t)
  const before = readFileSync(join(out, 'upload-plan.json'), 'utf8')
  await assert.rejects(
    () => stageAddon({ root, tag: 'v1.2.0', platform: 'linux-x64', out, sign: refuse }),
    /signing the add-on manifest failed/
  )
  assert.equal(readFileSync(join(out, 'upload-plan.json'), 'utf8'), before)
  writeFileSync(join(out, 'cortana/v1.2.0/cortana-addon-v1.2.0-linux-x64'), 'published')
  await assert.rejects(
    () => stageAddon({ root, tag: 'v1.2.0', platform: 'linux-x64', out, sign: signed }),
    /EEXIST/
  )
})

test('tar entries resolve ustar prefixes and pax long names', () => {
  const long = `Cortana.app/Contents/Resources/${'nested/'.repeat(14)}app/sidecars/cortana`
  const entries = [
    ...tarEntries(
      tar([
        ['short', 'a'],
        [long, 'runtime'],
      ])
    ),
  ]
  assert.deepEqual(
    entries.map(([name, bytes]) => [name, bytes.toString()]),
    [
      ['short', 'a'],
      [long, 'runtime'],
    ]
  )
})

test('a runtime that is not the one in the staged app payload is never signed', async (t) => {
  const { root, out } = fixture(t)
  writeFileSync(join(root, 'apps/desktop-electrobun/build/sidecars/cortana'), 'stale runtime')
  const before = readFileSync(join(out, 'upload-plan.json'), 'utf8')
  await assert.rejects(
    () => stageAddon({ root, tag: 'v1.2.0', platform: 'linux-x64', out, sign: signed }),
    /is not the runtime packaged in the staged app payload/
  )
  assert.equal(readFileSync(join(out, 'upload-plan.json'), 'utf8'), before)
  assert.throws(
    () => readFileSync(join(out, 'cortana/v1.2.0/cortana-addon-v1.2.0-linux-x64')),
    /ENOENT/
  )
})

test('signing refuses when no staged app archive packages a runtime', async (t) => {
  const { root, out } = fixture(t)
  writeFileSync(
    join(out, 'cortana/v1.2.0/Cortana-v1.2.0-linux-x64.tar.zst'),
    zstdCompressSync(tar([['Cortana/Resources/version.json', '{}']]))
  )
  await assert.rejects(
    () => stageAddon({ root, tag: 'v1.2.0', platform: 'linux-x64', out, sign: signed }),
    /no staged cortana\/v1\.2\.0 app archive packages a cortana runtime/
  )
})
