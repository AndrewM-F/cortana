import { readHostBytes, readHostText } from './operation-effect.ts'
import { createHash } from 'node:crypto'
import { constants } from 'node:fs'
import { copyFile, lstat, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { promisify } from 'node:util'
import { zstdDecompress } from 'node:zlib'
import { Effect } from 'effect'
import { addonAssetNames, SIGNING_KEY_CONFIG, tarEntries } from './sign-addon-manifest.ts'
import { runCiProcessEffect } from './ci-process.ts'
import { hostNative, hostSync } from './operation-effect.ts'
import type { HostOperationFailure } from './operation-effect.ts'

const decompress = promisify(zstdDecompress)
const IMMUTABLE = 'public, max-age=31536000, immutable'
function describe(key: string, bytes: Buffer, contentType: string) {
  return {
    key,
    size: bytes.length,
    sha256: createHash('sha256').update(bytes).digest('hex'),
    contentType,
    cacheControl: IMMUTABLE,
  }
}
type PlanObject = {
  key: string
  size: number
  sha256: string
  contentType?: string
  cacheControl?: string
}
type Plan = { objects: PlanObject[]; [key: string]: unknown }
type StageOptions = {
  root: string
  tag: string
  platform: string
  out: string
  signEffect?: (
    root: string,
    artifact: string,
    version: string,
    manifest: string
  ) => Effect.Effect<void, HostOperationFailure>
}

function readJson(path: string) {
  return Effect.gen(function* () {
    const text = yield* hostNative((signal) => readHostText(path, signal))
    return yield* hostSync(() => JSON.parse(text))
  })
}

export function assertAddonSigningConfiguredEffect(root: string, env: NodeJS.ProcessEnv) {
  return Effect.gen(function* () {
    const config = yield* readJson(join(root, SIGNING_KEY_CONFIG))
    if (!config.public_key)
      return yield* hostSync(() => {
        throw new Error(`${SIGNING_KEY_CONFIG} has no public key for ${config.key_id}`)
      })
    if (!env.CORTANA_ADDON_SIGNING_KEY)
      return yield* hostSync(() => {
        throw new Error('CORTANA_ADDON_SIGNING_KEY is not set')
      })
  })
}

function signWithCargo(root: string, artifact: string, version: string, manifest: string) {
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
        'sign-addon-manifest',
        '--',
        join(root, SIGNING_KEY_CONFIG),
        artifact,
        version,
        manifest,
      ],
      cwd: root,
      timeoutMs: Infinity,
      inheritStdio: true,
    })
    if (result.error || result.code !== 0)
      return yield* hostSync(() => {
        throw new Error('signing the add-on manifest failed')
      })
  })
}

function assertPackagedRuntimeEffect(
  out: string,
  plan: Plan,
  app: string,
  tag: string,
  runtime: Buffer
) {
  return Effect.gen(function* () {
    const expected = createHash('sha256').update(runtime).digest('hex')
    const archives = plan.objects.filter(
      (item) => item.key.startsWith(`${app}/${tag}/`) && item.key.endsWith('.tar.zst')
    )
    const packaged: string[] = []
    for (const archive of archives) {
      const compressed = yield* hostNative((signal) =>
        readHostBytes(join(out, archive.key), signal)
      )
      const tar = yield* hostNative(() => decompress(compressed))
      yield* hostSync(() => {
        for (const [name, bytes] of tarEntries(tar))
          if (/(?:^|\/)sidecars\/cortana(?:\.exe)?$/.test(name))
            packaged.push(createHash('sha256').update(bytes).digest('hex'))
      })
    }
    if (!packaged.length)
      return yield* hostSync(() => {
        throw new Error(`no staged ${app}/${tag} app archive packages a cortana runtime to compare`)
      })
    if (!packaged.includes(expected))
      return yield* hostSync(() => {
        throw new Error(
          `build/sidecars cortana (sha256 ${expected}) is not the runtime packaged in the staged app payload`
        )
      })
  })
}

function listAssetsEffect(
  path: string,
  tag: string,
  assets: { name: string; size: number; sha256: string }[]
) {
  return Effect.gen(function* () {
    const release = yield* readJson(path)
    if (release.tag !== tag || !Array.isArray(release.assets))
      return yield* hostSync(() => {
        throw new Error(`${path} does not describe ${tag}`)
      })
    for (const asset of assets) {
      const listed = release.assets.find((item: { name: string }) => item.name === asset.name)
      if (!listed) release.assets.push(asset)
      else if (listed.size !== asset.size || listed.sha256 !== asset.sha256)
        return yield* hostSync(() => {
          throw new Error(`immutable asset conflict: ${asset.name}`)
        })
    }
    return Buffer.from(`${JSON.stringify(release, null, 2)}\n`)
  })
}

export function stageAddonManifestEffect({
  root,
  tag,
  platform,
  out,
  signEffect = signWithCargo,
}: StageOptions) {
  return Effect.gen(function* () {
    const names = yield* hostSync(() => addonAssetNames(tag, platform))
    const config = yield* readJson(join(root, 'apps/desktop-electrobun/release-config.json'))
    const { app } = yield* hostSync(() => config.releaseFeed)
    const built = join(
      root,
      'apps/desktop-electrobun/build/sidecars',
      platform === 'windows-x64' ? 'cortana.exe' : 'cortana'
    )
    const artifactKey = `${app}/${tag}/${names.artifact}`
    const manifestKey = `${app}/${tag}/${names.manifest}`
    const planPath = join(out, 'upload-plan.json')
    const plan: Plan = yield* readJson(planPath)
    const runtime = yield* hostNative((signal) => readHostBytes(built, signal))
    yield* assertPackagedRuntimeEffect(out, plan, app, tag, runtime)
    const existingArtifact = yield* hostNative(() => lstat(join(out, artifactKey))).pipe(
      Effect.catch((failure) =>
        (failure.original as NodeJS.ErrnoException)?.code === 'ENOENT'
          ? Effect.succeed(undefined)
          : Effect.fail(failure)
      )
    )
    if (existingArtifact)
      return yield* hostSync(() => {
        const error = new Error(`EEXIST: ${join(out, artifactKey)}`) as NodeJS.ErrnoException
        error.code = 'EEXIST'
        throw error
      })
    return yield* Effect.scoped(
      Effect.gen(function* () {
        const temporary = yield* Effect.acquireRelease(
          hostNative(() => mkdtemp(join(tmpdir(), 'cortana-addon-stage-'))),
          (path) => Effect.promise(() => rm(path, { recursive: true, force: true }))
        )
        const artifact = join(temporary, names.artifact)
        const manifest = join(temporary, names.manifest)
        yield* hostNative(() => copyFile(built, artifact, constants.COPYFILE_EXCL))
        const artifactBytes = yield* hostNative((signal) => readHostBytes(artifact, signal))
        if (!artifactBytes.equals(runtime))
          return yield* hostSync(() => {
            throw new Error('build/sidecars cortana changed after package verification')
          })
        yield* signEffect(root, artifact, tag.slice(1), manifest)
        const signedArtifact = yield* hostNative((signal) => readHostBytes(artifact, signal))
        if (!signedArtifact.equals(runtime))
          return yield* hostSync(() => {
            throw new Error('build/sidecars cortana changed after package verification')
          })
        const manifestBytes = yield* hostNative((signal) => readHostBytes(manifest, signal))
        const objects = [
          describe(artifactKey, signedArtifact, 'application/octet-stream'),
          describe(manifestKey, manifestBytes, 'application/json'),
        ]
        const listed = objects.map(({ key, size, sha256 }) => ({
          name: key.slice(key.lastIndexOf('/') + 1),
          size,
          sha256,
        }))
        const documents: PlanObject[] = []
        for (const item of plan.objects) {
          if (item.key === `${app}/${tag}/release.json`) documents.push(item)
          else if (
            item.key.startsWith(`${app}/channels/`) &&
            (yield* readJson(join(out, item.key))).tag === tag
          )
            documents.push(item)
        }
        if (!documents.some((item) => item.key === `${app}/${tag}/release.json`))
          return yield* hostSync(() => {
            throw new Error(`the upload plan has no ${app}/${tag}/release.json`)
          })
        const rewritten: Array<[PlanObject, Buffer]> = []
        for (const item of documents)
          rewritten.push([item, yield* listAssetsEffect(join(out, item.key), tag, listed)])
        yield* Effect.gen(function* () {
          yield* hostNative(() =>
            mkdir(dirname(join(out, artifactKey)), { recursive: true, mode: 0o700 })
          )
          yield* hostNative(() =>
            copyFile(artifact, join(out, artifactKey), constants.COPYFILE_EXCL)
          )
          yield* hostNative(() =>
            copyFile(manifest, join(out, manifestKey), constants.COPYFILE_EXCL)
          )
          for (const [item, bytes] of rewritten) {
            yield* hostNative(() => writeFile(join(out, item.key), bytes))
            item.size = bytes.length
            item.sha256 = createHash('sha256').update(bytes).digest('hex')
          }
          const at = plan.objects.findIndex((item) => item.cacheControl !== IMMUTABLE)
          plan.objects.splice(at === -1 ? plan.objects.length : at, 0, ...objects)
          yield* hostNative(() => writeFile(planPath, `${JSON.stringify(plan, null, 2)}\n`))
        }).pipe(Effect.uninterruptible)
        return objects
      })
    )
  })
}
