import assert from 'node:assert/strict'
import { createHash, generateKeyPairSync, sign } from 'node:crypto'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import test from 'node:test'
import {
  SIGNING_KEY_CONFIG,
  verifySignedModelCatalog,
  verifySignedModelCatalogFile,
} from './check-model-catalog.ts'
import { stageModelCatalogEffect } from '../desktop/sign-model-catalog.ts'
import { hostSync, runHostOperation } from '../../tools/host/operation-effect.ts'

/** Stage with a synchronous fake in place of the cargo signer. */
const stageModelCatalog = ({ sign: signer, ...options }) =>
  runHostOperation(
    stageModelCatalogEffect({
      ...options,
      signEffect: (...args) => hostSync(() => signer(...args)),
    })
  )

const DOMAIN = 'cortana.model-catalog.signature.v1'
const syntheticBytes = Buffer.from('synthetic model bytes')
const catalogFixture = {
  contract_version: 'cortana.model-catalog.v1',
  models: [
    {
      id: 'Synthetic/Embed-Small',
      source_revision: '0123456789abcdef0123456789abcdef01234567',
      task: 'embed',
      quality_rank: 1,
      dimensions: 8,
      max_tokens: 32,
      license: {
        id: 'MIT',
        url: 'https://models.example.invalid/license',
        requires_acceptance: false,
      },
      supported_runtimes: ['synthetic-runtime'],
      supported_backends: ['cpu'],
      quantizations: [
        {
          name: 'q4_k_m',
          size_bytes: syntheticBytes.length,
          platforms: [{ os: 'linux', architecture: 'x86_64' }],
          runtimes: ['synthetic-runtime'],
          backends: ['cpu'],
          files: [
            {
              name: 'weights.gguf',
              url: 'https://models.example.invalid/weights.gguf',
              size_bytes: syntheticBytes.length,
              sha256: createHash('sha256').update(syntheticBytes).digest('hex'),
            },
          ],
        },
      ],
    },
  ],
}

const hash = (contents) => createHash('sha256').update(contents).digest('hex')

function signedFixture() {
  const pair = generateKeyPairSync('ed25519')
  const rawPublicKey = pair.publicKey.export({ format: 'der', type: 'spki' }).subarray(-32)
  const config = {
    key_id: 'synthetic-model-release-key',
    public_key: rawPublicKey.toString('base64'),
  }
  const digest = createHash('sha256').update(JSON.stringify(catalogFixture)).digest('hex')
  const message = Buffer.from(`${DOMAIN}\0${digest}`)
  const envelope = {
    catalog: catalogFixture,
    key_id: config.key_id,
    signature: sign(null, message, pair.privateKey).toString('base64'),
  }
  return { config, envelope, digest }
}

function stageFixture(t) {
  const directory = mkdtempSync(join(tmpdir(), 'model-catalog-release-test-'))
  t.after(() => rmSync(directory, { recursive: true, force: true }))
  const root = join(directory, 'repo')
  const out = join(directory, 'out')
  const keyPair = generateKeyPairSync('ed25519')
  const rawPublicKey = keyPair.publicKey.export({ format: 'der', type: 'spki' }).subarray(-32)
  const config = {
    key_id: 'synthetic-model-release-key',
    public_key: rawPublicKey.toString('base64'),
  }
  const configPath = join(root, SIGNING_KEY_CONFIG)
  const catalogPath = join(root, 'packaging/models/catalog-v1.json')
  writeJson(configPath, config)
  writeJson(catalogPath, catalogFixture)
  writeJson(join(root, 'apps/desktop-electrobun/release-config.json'), {
    releaseFeed: { app: 'cortana' },
  })

  const tag = 'v1.2.0'
  const releaseKey = `cortana/${tag}/release.json`
  const channelKey = 'cortana/channels/daily.json'
  const immutableKey = `cortana/${tag}/desktop.tar.zst`
  const release = { tag, assets: [] }
  const channel = { tag, assets: [] }
  writeJson(join(out, releaseKey), release)
  writeJson(join(out, channelKey), channel)
  writeFileSync(join(out, immutableKey), 'synthetic app archive')
  const releaseBytes = Buffer.from(`${JSON.stringify(release, null, 2)}\n`)
  const channelBytes = Buffer.from(`${JSON.stringify(channel, null, 2)}\n`)
  const immutableBytes = Buffer.from('synthetic app archive')
  const planPath = join(out, 'upload-plan.json')
  writeJson(planPath, {
    objects: [
      {
        key: immutableKey,
        size: immutableBytes.length,
        sha256: hash(immutableBytes),
        cacheControl: 'public, immutable',
      },
      {
        key: releaseKey,
        size: releaseBytes.length,
        sha256: hash(releaseBytes),
        cacheControl: 'no-cache',
      },
      {
        key: channelKey,
        size: channelBytes.length,
        sha256: hash(channelBytes),
        cacheControl: 'no-cache',
      },
    ],
  })
  return { root, out, tag, config, keyPair, planPath, releaseKey, channelKey }
}

function writeJson(path, value) {
  mkdirSync(dirname(path), { recursive: true })
  writeFileSync(path, `${JSON.stringify(value, null, 2)}\n`)
}

function testSigner(config, privateKey) {
  return (_root, catalogPath, signedPath) => {
    const catalog = JSON.parse(readFileSync(catalogPath, 'utf8'))
    const digest = createHash('sha256').update(JSON.stringify(catalog)).digest('hex')
    const signature = sign(null, Buffer.from(`${DOMAIN}\0${digest}`), privateKey)
    writeJson(signedPath, {
      catalog,
      key_id: config.key_id,
      signature: signature.toString('base64'),
    })
  }
}

test('model-domain signature verification accepts signed catalogs and rejects tampering', () => {
  const { config, envelope, digest } = signedFixture()
  assert.equal(verifySignedModelCatalog(envelope, config), digest)

  const tampered = structuredClone(envelope)
  tampered.catalog.models[0].quality_rank += 1
  assert.throws(() => verifySignedModelCatalog(tampered, config), /model_catalog_signature_invalid/)
})

test('Node verifier accepts the golden envelope produced by the Rust release signer', () => {
  const fixtureDir = new URL('../../tests/fixtures/', import.meta.url)
  const config = JSON.parse(
    readFileSync(new URL('model-catalog-v1.rust-public-key.synthetic.json', fixtureDir), 'utf8')
  )
  const envelope = JSON.parse(
    readFileSync(new URL('model-catalog-v1.rust-signed.synthetic.json', fixtureDir), 'utf8')
  )

  const digest = verifySignedModelCatalog(envelope, config)
  assert.equal(digest, '53dfd02ab126e9991b4a39a19ce0dbd1b8999888790278ffbae58b898a0d61aa')
})

test('release staging packages a real signed model-domain artifact in its release metadata', async (t) => {
  const fixture = stageFixture(t)
  const object = await stageModelCatalog({
    root: fixture.root,
    tag: fixture.tag,
    out: fixture.out,
    sign: testSigner(fixture.config, fixture.keyPair.privateKey),
  })
  const artifact = join(fixture.out, object.key)
  const signed = JSON.parse(readFileSync(artifact, 'utf8'))
  assert.equal(object.key, `cortana/${fixture.tag}/model-catalog-v1.json`)
  assert.equal(verifySignedModelCatalog(signed, fixture.config), object.catalogDigest)
  assert.equal(verifySignedModelCatalogFile(artifact, fixture.root), object.catalogDigest)

  const plan = JSON.parse(readFileSync(fixture.planPath, 'utf8'))
  assert.ok(plan.objects.some((item) => item.key === object.key))
  assert.ok(
    plan.objects.findIndex((item) => item.key === object.key) <
      plan.objects.findIndex((item) => item.key === fixture.releaseKey)
  )
  for (const key of [fixture.releaseKey, fixture.channelKey]) {
    const release = JSON.parse(readFileSync(join(fixture.out, key), 'utf8'))
    assert.ok(release.assets.some((asset) => asset.name === 'model-catalog-v1.json'))
  }

  const repeated = await stageModelCatalog({
    root: fixture.root,
    tag: fixture.tag,
    out: fixture.out,
    sign: testSigner(fixture.config, fixture.keyPair.privateKey),
  })
  assert.equal(repeated.sha256, object.sha256)
  assert.equal(
    JSON.parse(readFileSync(fixture.planPath, 'utf8')).objects.filter(
      (item) => item.key === object.key
    ).length,
    1
  )

  signed.catalog.models[0].quality_rank += 1
  writeJson(artifact, signed)
  assert.throws(
    () => verifySignedModelCatalogFile(artifact, fixture.root),
    /model_catalog_signature_invalid/
  )
  const beforeTamperedStage = readFileSync(fixture.planPath, 'utf8')
  await assert.rejects(
    () =>
      stageModelCatalog({
        root: fixture.root,
        tag: fixture.tag,
        out: fixture.out,
        sign: testSigner(fixture.config, fixture.keyPair.privateKey),
      }),
    /immutable asset conflict/
  )
  assert.equal(readFileSync(fixture.planPath, 'utf8'), beforeTamperedStage)
})

test('release staging rejects signatures from a key other than the configured trusted key', async (t) => {
  const fixture = stageFixture(t)
  const before = readFileSync(fixture.planPath, 'utf8')
  const wrongKey = generateKeyPairSync('ed25519')
  await assert.rejects(
    () =>
      stageModelCatalog({
        root: fixture.root,
        tag: fixture.tag,
        out: fixture.out,
        sign: testSigner(fixture.config, wrongKey.privateKey),
      }),
    /model_catalog_signature_invalid/
  )
  assert.equal(readFileSync(fixture.planPath, 'utf8'), before)
  assert.throws(() =>
    readFileSync(join(fixture.out, 'cortana', fixture.tag, 'model-catalog-v1.json'))
  )
})
