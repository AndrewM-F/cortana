// Sign and stage the App Library add-on for one desktop release platform. The
// shared release-local-desktop.sh runs it for cortana after release:publish
// has staged the R2 tree, and runs `--check` before building.
//
//   node scripts/desktop/sign-addon-manifest.ts --check
//   node scripts/desktop/sign-addon-manifest.ts <tag> <platform> <staged-tree>
//
// The add-on artifact is the `cortana` runtime that `build:release`
// (scripts/stage.ts --release) leaves in apps/desktop-electrobun/build/sidecars.
// It is copied into the staged tree as <app>/<tag>/cortana-addon-<tag>-<platform>
// (`.exe` on Windows), its signed cortana.addon.v1 manifest is written beside it
// as <asset>.addon.json by the sign-addon-manifest binary (crates/core), and both
// join upload-plan.json as immutable objects ahead of release.json, so they are
// uploaded before anything advertises the release. Both are also listed in the
// staged <tag>/release.json and in every staged channel pointer for the tag,
// which is where Adea's installer looks them up; the plan's entries for those
// documents are updated to the new bytes. The private key reaches only the
// signing process, through CORTANA_ADDON_SIGNING_KEY.
//
// Before signing, the runtime in build/sidecars must be byte-identical to the
// one packaged in the release's staged app archive (<tag>/*.tar.zst in the
// plan): a stale build/sidecars must never be signed and published as the
// add-on for a different app payload.

import { readHostBytes, readHostText } from './operation-effect.ts'
import { createHash } from 'node:crypto'
import { constants } from 'node:fs'
import { copyFile, lstat, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { promisify } from 'node:util'
import { zstdDecompress } from 'node:zlib'
import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.ts'
import { hostNative, hostSync } from './operation-effect.ts'
import type { HostOperationFailure } from './operation-effect.ts'

export const SIGNING_KEY_CONFIG = 'packaging/app-library/signing-key.json'
const PLATFORMS = new Set(['macos-arm64', 'windows-x64', 'linux-x64'])

const decompress = promisify(zstdDecompress)
const IMMUTABLE = 'public, max-age=31536000, immutable'

/** The add-on's release asset names for one tag and platform. */
export function addonAssetNames(tag: string, platform: string) {
  if (!/^v\d+\.\d+\.\d+(?:-dev\.\d+)?$/.test(tag)) throw new Error(`invalid release tag ${tag}`)
  if (!PLATFORMS.has(platform)) throw new Error(`invalid release platform ${platform}`)
  const artifact = `cortana-addon-${tag}-${platform}${platform === 'windows-x64' ? '.exe' : ''}`
  return { artifact, manifest: `${artifact}.addon.json` }
}

/** Each `[name, bytes]` regular-file entry of a tar archive (ustar, GNU long names, pax paths). */
export function* tarEntries(archive: Buffer): Generator<[string, Buffer]> {
  let offset = 0
  let longName
  while (offset + 512 <= archive.length) {
    const header = archive.subarray(offset, offset + 512)
    if (header.every((byte) => byte === 0)) return
    const field = (start: number, length: number) => {
      const raw = header.subarray(start, start + length)
      const end = raw.indexOf(0)
      return raw.subarray(0, end === -1 ? length : end).toString('utf8')
    }
    const size = Number.parseInt(field(124, 12).trim() || '0', 8)
    const type = field(156, 1) || '0'
    const prefix = field(257, 6).startsWith('ustar') ? field(345, 155) : ''
    const body = archive.subarray(offset + 512, offset + 512 + size)
    offset += 512 + Math.ceil(size / 512) * 512
    if (type === 'L') {
      longName = body.toString('utf8').replace(/\0+$/, '')
      continue
    }
    if (type === 'x') {
      const path = /(?:^|\n)\d+ path=([^\n]*)\n/.exec(body.toString('utf8'))
      if (path) longName = path[1]
      continue
    }
    const name = longName ?? (prefix ? `${prefix}/${field(0, 100)}` : field(0, 100))
    longName = undefined
    if (type === '0' || type === '7') yield [name, body]
  }
}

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

/** Refuse unless the key and its public half are both present, before anything is built. */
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

/** The default signer: crates/core's sign-addon-manifest, which verifies before it writes. */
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

/**
 * Refuse unless `runtime` is the runtime packaged in the staged app archive for `tag`: some
 * `<app>/<tag>/*.tar.zst` in the plan must hold a `sidecars/cortana[.exe]` with the same sha256.
 * Archives of other platforms may hold other runtimes; none matching is a mismatch.
 */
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

/**
 * List `assets` in a staged release document (release.json or a channel pointer for `tag`) and
 * return its new bytes. An entry the feed already lists must match exactly: an asset is immutable.
 */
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

/**
 * Copy the built add-on artifact into the staged tree, sign its manifest beside it, add both to
 * the upload plan after the other immutable assets and before release.json, and list both in the
 * staged release.json and channel pointers for the tag.
 */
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
