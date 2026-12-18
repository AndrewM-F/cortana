import { readHostBytes, readHostText } from './operation-effect.ts'
import { createHash } from 'node:crypto'
import { constants } from 'node:fs'
import { copyFile, lstat, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { Effect } from 'effect'
import { SIGNING_KEY_CONFIG, verifySignedModelCatalog } from './check-model-catalog.ts'
import { runCiProcessEffect } from './ci-process.ts'
import { hostNative, hostSync } from './operation-effect.ts'
import type { HostOperationFailure } from './operation-effect.ts'

const SOURCE = 'packaging/models/catalog-v1.json'
const ASSET = 'model-catalog-v1.json'
const IMMUTABLE = 'public, max-age=31536000, immutable'
const RELEASE_TAG = /^v\d+\.\d+\.\d+(?:-dev\.\d+)?$/
type PlanObject = { key: string; size: number; sha256: string; cacheControl?: string }
type Plan = { objects: PlanObject[]; [key: string]: unknown }
type StageOptions = {
  root: string
  tag: string
  out: string
  signEffect?: (
    root: string,
    input: string,
    output: string
  ) => Effect.Effect<void, HostOperationFailure>
}

function readJsonEffect(path: string, code: string) {
  return Effect.gen(function* () {
    const text = yield* hostNative((signal) => readHostText(path, signal))
    return yield* hostSync(() => JSON.parse(text))
  }).pipe(
    Effect.catch(() =>
      hostSync(() => {
        throw new Error(code)
      })
    )
  )
}

function signingConfigEffect(root: string) {
  return Effect.gen(function* () {
    const config = yield* readJsonEffect(
      join(root, SIGNING_KEY_CONFIG),
      'model_catalog_signing_config_invalid'
    )
    if (
      !config ||
      typeof config !== 'object' ||
      typeof config.key_id !== 'string' ||
      !config.key_id ||
      typeof config.public_key !== 'string' ||
      !config.public_key
    )
      return yield* hostSync(() => {
        throw new Error('model_catalog_signing_config_invalid')
      })
    return config
  })
}

export function assertModelCatalogSigningConfiguredEffect(root: string, env: NodeJS.ProcessEnv) {
  return Effect.gen(function* () {
    yield* signingConfigEffect(root)
    const catalog = yield* readJsonEffect(join(root, SOURCE), 'model_catalog_source_invalid')
    if (
      catalog?.contract_version !== 'cortana.model-catalog.v1' ||
      !Array.isArray(catalog.models) ||
      catalog.models.length === 0
    )
      return yield* hostSync(() => {
        throw new Error('model_catalog_source_invalid')
      })
    if (typeof env.CORTANA_ADDON_SIGNING_KEY !== 'string' || !env.CORTANA_ADDON_SIGNING_KEY)
      return yield* hostSync(() => {
        throw new Error('CORTANA_ADDON_SIGNING_KEY is not set')
      })
  })
}

function signWithCargoEffect(root: string, input: string, output: string) {
  return Effect.gen(function* () {
    const result = yield* runCiProcessEffect({
      command: 'cargo',
      args: [
        'run',
        '--locked',
        '--quiet',
        '-p',
        'cortana-core',
        '--bin',
        'sign-model-catalog',
        '--',
        join(root, SIGNING_KEY_CONFIG),
        input,
        output,
      ],
      cwd: root,
      timeoutMs: Infinity,
      inheritStdio: true,
    })
    if (result.error || result.code !== 0)
      return yield* hostSync(() => {
        throw new Error('model_catalog_signing_failed')
      })
  })
}

function listAssetsEffect(
  path: string,
  tag: string,
  asset: { name: string; size: number; sha256: string }
) {
  return Effect.gen(function* () {
    const release = yield* readJsonEffect(path, 'model_catalog_release_document_invalid')
    if (release.tag !== tag || !Array.isArray(release.assets))
      return yield* hostSync(() => {
        throw new Error('model_catalog_release_document_invalid')
      })
    const listed = release.assets.find((item: { name: string }) => item.name === asset.name)
    if (!listed) release.assets.push(asset)
    else if (listed.size !== asset.size || listed.sha256 !== asset.sha256)
      return yield* hostSync(() => {
        throw new Error(`immutable asset conflict: ${asset.name}`)
      })
    return Buffer.from(`${JSON.stringify(release, null, 2)}\n`)
  })
}

function publishImmutableEffect(signedPath: string, artifactPath: string, signedBytes: Buffer) {
  return Effect.gen(function* () {
    const metadata = yield* hostNative(() => lstat(artifactPath)).pipe(
      Effect.catch((failure) =>
        (failure.original as NodeJS.ErrnoException)?.code === 'ENOENT'
          ? Effect.succeed(undefined)
          : Effect.fail(failure)
      )
    )
    if (metadata) {
      if (!metadata.isFile() || metadata.isSymbolicLink())
        return yield* hostSync(() => {
          throw new Error(`immutable asset conflict: ${ASSET}`)
        })
      const existing = yield* hostNative((signal) => readHostBytes(artifactPath, signal))
      if (!existing.equals(signedBytes))
        return yield* hostSync(() => {
          throw new Error(`immutable asset conflict: ${ASSET}`)
        })
      return
    }
    yield* hostNative(() => mkdir(dirname(artifactPath), { recursive: true, mode: 0o700 }))
    yield* hostNative(() => copyFile(signedPath, artifactPath, constants.COPYFILE_EXCL))
  })
}

export function stageModelCatalogEffect({
  root,
  tag,
  out,
  signEffect = signWithCargoEffect,
}: StageOptions) {
  return Effect.gen(function* () {
    if (typeof tag !== 'string' || !RELEASE_TAG.test(tag))
      return yield* hostSync(() => {
        throw new Error('invalid release tag')
      })
    const config = yield* readJsonEffect(
      join(root, 'apps/desktop-electrobun/release-config.json'),
      'model_catalog_release_config_invalid'
    )
    const app = config?.releaseFeed?.app
    if (typeof app !== 'string' || !/^[a-z0-9-]+$/.test(app))
      return yield* hostSync(() => {
        throw new Error('model_catalog_release_config_invalid')
      })
    const planPath = join(out, 'upload-plan.json')
    const plan: Plan = yield* readJsonEffect(planPath, 'model_catalog_upload_plan_invalid')
    if (!Array.isArray(plan.objects))
      return yield* hostSync(() => {
        throw new Error('model_catalog_upload_plan_invalid')
      })
    return yield* Effect.scoped(
      Effect.gen(function* () {
        const temporary = yield* Effect.acquireRelease(
          hostNative(() => mkdtemp(join(tmpdir(), 'cortana-model-catalog-'))),
          (path) => Effect.promise(() => rm(path, { recursive: true, force: true }))
        )
        const signedPath = join(temporary, ASSET)
        yield* signEffect(root, join(root, SOURCE), signedPath)
        const signed = yield* readJsonEffect(signedPath, 'model_catalog_signed_output_invalid')
        const keyConfig = yield* signingConfigEffect(root)
        const digest = yield* hostSync(() => verifySignedModelCatalog(signed, keyConfig))
        const signedBytes = yield* hostNative((signal) => readHostBytes(signedPath, signal))
        const key = `${app}/${tag}/${ASSET}`
        const object = {
          key,
          size: signedBytes.length,
          sha256: createHash('sha256').update(signedBytes).digest('hex'),
          contentType: 'application/json',
          cacheControl: IMMUTABLE,
        }
        const listedAsset = { name: ASSET, size: object.size, sha256: object.sha256 }
        const releaseKey = `${app}/${tag}/release.json`
        const documents: PlanObject[] = []
        for (const item of plan.objects) {
          if (item.key === releaseKey) documents.push(item)
          else if (
            item.key.startsWith(`${app}/channels/`) &&
            (yield* readJsonEffect(join(out, item.key), 'model_catalog_release_document_invalid'))
              .tag === tag
          )
            documents.push(item)
        }
        if (!documents.some((item) => item.key === releaseKey))
          return yield* hostSync(() => {
            throw new Error(`model catalog release has no ${releaseKey}`)
          })
        const rewritten: Array<[PlanObject, Buffer]> = []
        for (const item of documents)
          rewritten.push([item, yield* listAssetsEffect(join(out, item.key), tag, listedAsset)])
        const existing = plan.objects.find((item) => item.key === key)
        if (existing && (existing.size !== object.size || existing.sha256 !== object.sha256))
          return yield* hostSync(() => {
            throw new Error(`immutable asset conflict: ${ASSET}`)
          })
        yield* Effect.gen(function* () {
          yield* publishImmutableEffect(signedPath, join(out, key), signedBytes)
          for (const [item, bytes] of rewritten) {
            yield* hostNative(() => writeFile(join(out, item.key), bytes))
            item.size = bytes.length
            item.sha256 = createHash('sha256').update(bytes).digest('hex')
          }
          if (!existing) {
            const at = plan.objects.findIndex((item) => item.cacheControl !== IMMUTABLE)
            plan.objects.splice(at === -1 ? plan.objects.length : at, 0, object)
          }
          yield* hostNative(() => writeFile(planPath, `${JSON.stringify(plan, null, 2)}\n`))
        }).pipe(Effect.uninterruptible)
        return { ...object, catalogDigest: digest }
      })
    )
  })
}
