#!/usr/bin/env node

import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import {
  constants,
  copyFileSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { SIGNING_KEY_CONFIG, verifySignedModelCatalog } from './check-model-catalog.mjs'
import { Cause, Effect, Exit, Result } from 'effect'

const repositoryRoot = resolve(fileURLToPath(new URL('../..', import.meta.url)))
const MODEL_CATALOG_SOURCE = 'packaging/models/catalog-v1.json'
const MODEL_CATALOG_ASSET = 'model-catalog-v1.json'
const IMMUTABLE = 'public, max-age=31536000, immutable'
const RELEASE_TAG = /^v\d+\.\d+\.\d+(?:-dev\.\d+)?$/

/** @param {string} path @param {string} code */
function readJson(path, code) {
  try {
    return JSON.parse(readFileSync(path, 'utf8'))
  } catch {
    throw new Error(code)
  }
}

/** @param {string} root */
function signingConfig(root) {
  const config = readJson(join(root, SIGNING_KEY_CONFIG), 'model_catalog_signing_config_invalid')
  if (
    !config ||
    typeof config !== 'object' ||
    typeof config.key_id !== 'string' ||
    !config.key_id ||
    typeof config.public_key !== 'string' ||
    !config.public_key
  ) {
    throw new Error('model_catalog_signing_config_invalid')
  }
  return config
}

/** @template A @param {Effect.Effect<A>} effect @returns {A} */
function runSync(effect) {
  const exit = Effect.runSyncExit(effect)
  if (Exit.isSuccess(exit)) return exit.value
  const defect = Cause.findDefect(exit.cause)
  if (Result.isSuccess(defect)) throw defect.success
  throw new Error('model catalog staging interrupted')
}

/** @param {string} root @param {NodeJS.ProcessEnv} env */
function signingConfiguredEffect(root, env) {
  return Effect.gen(function* () {
    yield* Effect.sync(() => signingConfig(root))
    const catalog = yield* Effect.sync(() =>
      readJson(join(root, MODEL_CATALOG_SOURCE), 'model_catalog_source_invalid')
    )
    if (
      catalog?.contract_version !== 'cortana.model-catalog.v1' ||
      !Array.isArray(catalog.models) ||
      catalog.models.length === 0
    ) {
      throw new Error('model_catalog_source_invalid')
    }
    if (typeof env.CORTANA_ADDON_SIGNING_KEY !== 'string' || !env.CORTANA_ADDON_SIGNING_KEY) {
      throw new Error('CORTANA_ADDON_SIGNING_KEY is not set')
    }
  })
}

/** @param {string} root @param {NodeJS.ProcessEnv} env */
export function assertModelCatalogSigningConfigured(root, env) {
  runSync(signingConfiguredEffect(root, env))
}

/** @param {string} root @param {string} catalogPath @param {string} signedCatalogPath */
function signWithCargo(root, catalogPath, signedCatalogPath) {
  const result = spawnSync(
    'cargo',
    [
      'run',
      '--locked',
      '--quiet',
      '-p',
      'cortana-core',
      '--bin',
      'sign-model-catalog',
      '--',
      join(root, SIGNING_KEY_CONFIG),
      catalogPath,
      signedCatalogPath,
    ],
    { cwd: root, stdio: 'inherit' }
  )
  if (result.status !== 0) throw new Error('model_catalog_signing_failed')
}

/** @param {string} key @param {Buffer} bytes */
function describe(key, bytes) {
  return {
    key,
    size: bytes.length,
    sha256: createHash('sha256').update(bytes).digest('hex'),
    contentType: 'application/json',
    cacheControl: IMMUTABLE,
  }
}

/** @param {string} path @param {string} tag @param {{name: string, size: number, sha256: string}[]} assets */
function listAssets(path, tag, assets) {
  const release = readJson(path, 'model_catalog_release_document_invalid')
  if (release.tag !== tag || !Array.isArray(release.assets)) {
    throw new Error('model_catalog_release_document_invalid')
  }
  for (const asset of assets) {
    const listed = release.assets.find(
      (/** @type {{name: string}} */ item) => item.name === asset.name
    )
    if (!listed) release.assets.push(asset)
    else if (listed.size !== asset.size || listed.sha256 !== asset.sha256) {
      throw new Error(`immutable asset conflict: ${asset.name}`)
    }
  }
  return Buffer.from(`${JSON.stringify(release, null, 2)}\n`)
}

/** @param {string} signedPath @param {string} artifactPath @param {Buffer} signedBytes */
function publishImmutableArtifact(signedPath, artifactPath, signedBytes) {
  try {
    const metadata = lstatSync(artifactPath)
    if (!metadata.isFile() || metadata.isSymbolicLink()) {
      throw new Error(`immutable asset conflict: ${MODEL_CATALOG_ASSET}`)
    }
    if (!readFileSync(artifactPath).equals(signedBytes)) {
      throw new Error(`immutable asset conflict: ${MODEL_CATALOG_ASSET}`)
    }
    return
  } catch (error) {
    if (/** @type {NodeJS.ErrnoException} */ (error).code !== 'ENOENT') throw error
  }
  mkdirSync(dirname(artifactPath), { recursive: true, mode: 0o700 })
  copyFileSync(signedPath, artifactPath, constants.COPYFILE_EXCL)
}

/** @typedef {{key: string, size: number, sha256: string, cacheControl?: string}} PlanObject */
/** @typedef {{objects: PlanObject[], [key: string]: unknown}} Plan */
/** @typedef {{root?: string, tag: string, out: string, sign?: typeof signWithCargo}} StageOptions */
/** @param {StageOptions} options */
function stageModelCatalogEffect({ root = repositoryRoot, tag, out, sign = signWithCargo }) {
  return Effect.uninterruptible(
    Effect.gen(function* () {
      if (typeof tag !== 'string' || !RELEASE_TAG.test(tag)) throw new Error('invalid release tag')
      const config = yield* Effect.sync(() =>
        readJson(
          join(root, 'apps/desktop-electrobun/release-config.json'),
          'model_catalog_release_config_invalid'
        )
      )
      const app = config?.releaseFeed?.app
      if (typeof app !== 'string' || !/^[a-z0-9-]+$/.test(app)) {
        throw new Error('model_catalog_release_config_invalid')
      }
      const planPath = join(out, 'upload-plan.json')
      /** @type {Plan} */
      const plan = yield* Effect.sync(() => readJson(planPath, 'model_catalog_upload_plan_invalid'))
      if (!Array.isArray(plan.objects)) throw new Error('model_catalog_upload_plan_invalid')

      const tempDirectory = yield* Effect.sync(() =>
        mkdtempSync(join(tmpdir(), 'cortana-model-catalog-'))
      )
      const result = yield* Effect.exit(
        Effect.gen(function* () {
          const signedPath = join(tempDirectory, MODEL_CATALOG_ASSET)
          yield* Effect.sync(() => sign(root, join(root, MODEL_CATALOG_SOURCE), signedPath))
          const signed = yield* Effect.sync(() =>
            readJson(signedPath, 'model_catalog_signed_output_invalid')
          )
          const digest = yield* Effect.sync(() =>
            verifySignedModelCatalog(signed, signingConfig(root))
          )
          const signedBytes = yield* Effect.sync(() => readFileSync(signedPath))
          const key = `${app}/${tag}/${MODEL_CATALOG_ASSET}`
          const artifactPath = join(out, key)
          const object = describe(key, signedBytes)
          const listedAsset = {
            name: MODEL_CATALOG_ASSET,
            size: object.size,
            sha256: object.sha256,
          }

          const releaseKey = `${app}/${tag}/release.json`
          const documents = yield* Effect.sync(() =>
            plan.objects.filter((item) => {
              if (item.key === releaseKey) return true
              if (!item.key.startsWith(`${app}/channels/`)) return false
              return (
                readJson(join(out, item.key), 'model_catalog_release_document_invalid').tag === tag
              )
            })
          )
          if (!documents.some((item) => item.key === releaseKey)) {
            throw new Error(`model catalog release has no ${releaseKey}`)
          }
          const rewritten = yield* Effect.sync(() =>
            documents.map(
              (item) =>
                /** @type {[PlanObject, Buffer]} */ ([
                  item,
                  listAssets(join(out, item.key), tag, [listedAsset]),
                ])
            )
          )
          const existing = plan.objects.find((item) => item.key === key)
          if (existing && (existing.size !== object.size || existing.sha256 !== object.sha256)) {
            throw new Error(`immutable asset conflict: ${MODEL_CATALOG_ASSET}`)
          }
          yield* Effect.sync(() => publishImmutableArtifact(signedPath, artifactPath, signedBytes))
          for (const [item, bytes] of rewritten) {
            yield* Effect.sync(() => writeFileSync(join(out, item.key), bytes))
            item.size = bytes.length
            item.sha256 = createHash('sha256').update(bytes).digest('hex')
          }
          if (!existing) {
            const at = plan.objects.findIndex((item) => item.cacheControl !== IMMUTABLE)
            plan.objects.splice(at === -1 ? plan.objects.length : at, 0, object)
          }
          yield* Effect.sync(() => writeFileSync(planPath, `${JSON.stringify(plan, null, 2)}\n`))
          return { ...object, catalogDigest: digest }
        })
      )
      yield* Effect.sync(() => rmSync(tempDirectory, { recursive: true, force: true }))
      if (Exit.isFailure(result)) return yield* Effect.failCause(result.cause)
      return result.value
    })
  )
}

/** @param {StageOptions} options */
export function stageModelCatalog(options) {
  return runSync(stageModelCatalogEffect(options))
}
