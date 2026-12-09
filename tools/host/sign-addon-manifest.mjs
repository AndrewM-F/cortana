#!/usr/bin/env node
// Sign and stage the App Library add-on for one desktop release platform. The
// shared release-local-desktop.sh runs it for cortana after release:publish
// has staged the R2 tree, and runs `--check` before building.
//
//   node scripts/desktop/sign-addon-manifest.mjs --check
//   node scripts/desktop/sign-addon-manifest.mjs <tag> <platform> <staged-tree>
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

import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { constants, copyFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { zstdDecompressSync } from 'node:zlib'
import { Cause, Effect, Exit, Result } from 'effect'

const repositoryRoot = resolve(fileURLToPath(new URL('../..', import.meta.url)))
export const SIGNING_KEY_CONFIG = 'packaging/app-library/signing-key.json'
const PLATFORMS = new Set(['macos-arm64', 'windows-x64', 'linux-x64'])
const IMMUTABLE = 'public, max-age=31536000, immutable'

/** The add-on's release asset names for one tag and platform.
 * @param {string} tag @param {string} platform
 */
export function addonAssetNames(tag, platform) {
  if (!/^v\d+\.\d+\.\d+(?:-dev\.\d+)?$/.test(tag)) throw new Error(`invalid release tag ${tag}`)
  if (!PLATFORMS.has(platform)) throw new Error(`invalid release platform ${platform}`)
  const artifact = `cortana-addon-${tag}-${platform}${platform === 'windows-x64' ? '.exe' : ''}`
  return { artifact, manifest: `${artifact}.addon.json` }
}

/** @template A @param {Effect.Effect<A>} effect @returns {A} */
function runSync(effect) {
  const exit = Effect.runSyncExit(effect)
  if (Exit.isSuccess(exit)) return exit.value
  const defect = Cause.findDefect(exit.cause)
  if (Result.isSuccess(defect)) throw defect.success
  throw new Error('add-on staging interrupted')
}

/** @param {string} root @param {NodeJS.ProcessEnv} env */
function signingConfiguredEffect(root, env) {
  return Effect.gen(function* () {
    const config = yield* Effect.sync(() =>
      JSON.parse(readFileSync(join(root, SIGNING_KEY_CONFIG), 'utf8'))
    )
    if (!config.public_key)
      throw new Error(`${SIGNING_KEY_CONFIG} has no public key for ${config.key_id}`)
    if (!env.CORTANA_ADDON_SIGNING_KEY) throw new Error('CORTANA_ADDON_SIGNING_KEY is not set')
  })
}

/** Refuse unless the key and its public half are both present, before anything is built.
 * @param {string} root @param {NodeJS.ProcessEnv} env
 */
export function assertSigningConfigured(root, env) {
  runSync(signingConfiguredEffect(root, env))
}

/** The default signer: crates/core's sign-addon-manifest, which verifies before it writes.
 * @param {string} root @param {string} artifact @param {string} version @param {string} manifest
 */
function signWithCargo(root, artifact, version, manifest) {
  const result = spawnSync(
    'cargo',
    [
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
    { cwd: root, stdio: 'inherit' }
  )
  if (result.status !== 0) throw new Error('signing the add-on manifest failed')
}

/**
 * List `assets` in a staged release document (release.json or a channel pointer for `tag`) and
 * return its new bytes. An entry the feed already lists must match exactly: an asset is immutable.
 * @param {string} path @param {string} tag @param {{name: string, size: number, sha256: string}[]} assets
 */
function listAssets(path, tag, assets) {
  const release = JSON.parse(readFileSync(path, 'utf8'))
  if (release.tag !== tag || !Array.isArray(release.assets))
    throw new Error(`${path} does not describe ${tag}`)
  for (const asset of assets) {
    const listed = release.assets.find(
      (/** @type {{name: string}} */ item) => item.name === asset.name
    )
    if (!listed) release.assets.push(asset)
    else if (listed.size !== asset.size || listed.sha256 !== asset.sha256)
      throw new Error(`immutable asset conflict: ${asset.name}`)
  }
  // One field per line, name before sha256, like the framework writes it.
  return Buffer.from(`${JSON.stringify(release, null, 2)}\n`)
}

/** Each `[name, bytes]` regular-file entry of a tar archive (ustar, GNU long names, pax paths).
 * @param {Buffer} archive @returns {Generator<[string, Buffer]>}
 */
export function* tarEntries(archive) {
  let offset = 0
  let longName
  while (offset + 512 <= archive.length) {
    const header = archive.subarray(offset, offset + 512)
    if (header.every((byte) => byte === 0)) return
    const field = (/** @type {number} */ start, /** @type {number} */ length) => {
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

/**
 * Refuse unless `runtime` is the runtime packaged in the staged app archive for `tag`: some
 * `<app>/<tag>/*.tar.zst` in the plan must hold a `sidecars/cortana[.exe]` with the same sha256.
 * Archives of other platforms may hold other runtimes; none matching is a mismatch.
 */
/** @typedef {{ key: string, size: number, sha256: string, contentType?: string, cacheControl?: string }} PlanObject */
/** @typedef {{ objects: PlanObject[], [key: string]: unknown }} Plan */
/** @typedef {{out: string, plan: Plan, app: string, tag: string, runtime: Buffer}} RuntimeCheck */

/** @param {RuntimeCheck} options */
function packagedRuntimeEffect({ out, plan, app, tag, runtime }) {
  return Effect.gen(function* () {
    const expected = createHash('sha256').update(runtime).digest('hex')
    const archives = plan.objects.filter(
      (item) => item.key.startsWith(`${app}/${tag}/`) && item.key.endsWith('.tar.zst')
    )
    /** @type {string[]} */
    const packaged = []
    for (const archive of archives) {
      const tar = yield* Effect.sync(() => zstdDecompressSync(readFileSync(join(out, archive.key))))
      for (const [name, bytes] of tarEntries(tar))
        if (/(?:^|\/)sidecars\/cortana(?:\.exe)?$/.test(name))
          packaged.push(createHash('sha256').update(bytes).digest('hex'))
    }
    if (!packaged.length)
      throw new Error(`no staged ${app}/${tag} app archive packages a cortana runtime to compare`)
    if (!packaged.includes(expected))
      throw new Error(
        `build/sidecars cortana (sha256 ${expected}) is not the runtime packaged in the staged app payload`
      )
  })
}

/** @param {RuntimeCheck} options */
export function assertPackagedRuntime(options) {
  runSync(packagedRuntimeEffect(options))
}

/** @param {string} out @param {string} key @param {string} contentType */
function describe(out, key, contentType) {
  const bytes = readFileSync(join(out, key))
  return {
    key,
    size: bytes.length,
    sha256: createHash('sha256').update(bytes).digest('hex'),
    contentType,
    cacheControl: IMMUTABLE,
  }
}

/**
 * Copy the built add-on artifact into the staged tree, sign its manifest beside it, add both to
 * the upload plan after the other immutable assets and before release.json, and list both in the
 * staged release.json and channel pointers for the tag.
 */
/** @typedef {{root?: string, tag: string, platform: string, out: string, sign?: typeof signWithCargo}} StageOptions */
/** @param {StageOptions} options */
function stageAddonEffect({ root = repositoryRoot, tag, platform, out, sign = signWithCargo }) {
  return Effect.gen(function* () {
    const names = addonAssetNames(tag, platform)
    const { app } = yield* Effect.sync(
      () =>
        JSON.parse(readFileSync(join(root, 'apps/desktop-electrobun/release-config.json'), 'utf8'))
          .releaseFeed
    )
    const built = join(
      root,
      'apps/desktop-electrobun/build/sidecars',
      platform === 'windows-x64' ? 'cortana.exe' : 'cortana'
    )
    const artifactKey = `${app}/${tag}/${names.artifact}`
    const manifestKey = `${app}/${tag}/${names.manifest}`
    const planPath = join(out, 'upload-plan.json')
    /** @type {Plan} */
    const plan = yield* Effect.sync(() => JSON.parse(readFileSync(planPath, 'utf8')))
    const runtime = yield* Effect.sync(() => readFileSync(built))
    yield* packagedRuntimeEffect({ out, plan, app, tag, runtime })
    yield* Effect.sync(() =>
      mkdirSync(dirname(join(out, artifactKey)), { recursive: true, mode: 0o700 })
    )
    yield* Effect.sync(() => copyFileSync(built, join(out, artifactKey), constants.COPYFILE_EXCL))
    yield* Effect.sync(() =>
      sign(root, join(out, artifactKey), tag.slice(1), join(out, manifestKey))
    )
    const objects = yield* Effect.sync(() => [
      describe(out, artifactKey, 'application/octet-stream'),
      describe(out, manifestKey, 'application/json'),
    ])
    const listed = objects.map(({ key, size, sha256 }) => ({
      name: key.slice(key.lastIndexOf('/') + 1),
      size,
      sha256,
    }))
    const documents = yield* Effect.sync(() =>
      plan.objects.filter(
        (item) =>
          item.key === `${app}/${tag}/release.json` ||
          (item.key.startsWith(`${app}/channels/`) &&
            JSON.parse(readFileSync(join(out, item.key), 'utf8')).tag === tag)
      )
    )
    if (!documents.some((item) => item.key === `${app}/${tag}/release.json`))
      throw new Error(`the upload plan has no ${app}/${tag}/release.json`)
    const rewritten = yield* Effect.sync(() =>
      documents.map(
        (item) =>
          /** @type {[PlanObject, Buffer]} */ ([item, listAssets(join(out, item.key), tag, listed)])
      )
    )
    for (const [item, bytes] of rewritten) {
      yield* Effect.sync(() => writeFileSync(join(out, item.key), bytes))
      item.size = bytes.length
      item.sha256 = createHash('sha256').update(bytes).digest('hex')
    }
    const at = plan.objects.findIndex((item) => item.cacheControl !== IMMUTABLE)
    plan.objects.splice(at === -1 ? plan.objects.length : at, 0, ...objects)
    yield* Effect.sync(() => writeFileSync(planPath, `${JSON.stringify(plan, null, 2)}\n`))
    return objects
  })
}

/** @param {StageOptions} options */
export function stageAddon(options) {
  return runSync(stageAddonEffect(options))
}
