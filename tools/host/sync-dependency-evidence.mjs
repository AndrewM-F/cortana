#!/usr/bin/env node
// Restores the release evidence a dependency update must carry, so an ordinary Bun or Renovate
// lock regeneration cannot drop it (cortana#215):
//
//   node scripts/release/sync-dependency-evidence.mjs           rewrite the evidence in place
//   node scripts/release/sync-dependency-evidence.mjs --check   change nothing; exit 1 when it is stale
//
// 1. bun.lock: the apps/web workspace version keeps exactly one `// x-release-please-version`
//    marker, and the marked version is the one apps/web/package.json declares.
// 2. NOTICE: every `# <package> <version> published <file>` section is regenerated from that file
//    inside the package's published npm archive, at the version the manifests declare.
// 3. scripts/release/release-package-pins.json: independently verified App Framework and Release Tools
//    versions and sha512 receipts are regenerated from published archives.
//
// Nothing is copied from bun.lock. Each archive is downloaded from its canonical registry.npmjs.org
// URL, its bytes must hash to the registry's published sha512, and the package.json inside it must
// name the expected package and version. The existing release consistency guard and the release
// workflow test then check the lock against this evidence, unchanged.
import { createHash } from 'node:crypto'
import { readFile, writeFile } from 'node:fs/promises'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { gunzipSync } from 'node:zlib'
import { Effect } from 'effect'
import {
  readBoundedEffect,
  requireEvidence,
  untilInterruptedEffect,
} from './dependency-evidence-io.mjs'
import {
  HostOperationFailure,
  hostIo,
  hostNative,
  hostSync,
  runHostOperation,
} from './operation-effect.mjs'

/** @typedef {{version?: string, dependencies?: Record<string, string>, devDependencies?: Record<string, string>, peerDependencies?: Record<string, string>, optionalDependencies?: Record<string, string>}} PackageManifest */
/** @typedef {Record<string, PackageManifest>} Manifests */
/** @typedef {{integrity: string, files: Map<string, Uint8Array>}} VerifiedArchive */
/** @typedef {(name: string, version: string) => Effect.Effect<VerifiedArchive, HostOperationFailure>} ArchiveEffect */
/** @typedef {(name: string, version: string) => Promise<VerifiedArchive>} ArchivePort */
/** @typedef {(url: string, options: RequestInit) => Promise<Response>} EvidenceFetch */
/** @typedef {{root?: string, fetchImpl?: EvidenceFetch, write?: (path: string, data: string) => void | Promise<void>, signal?: AbortSignal}} EvidenceCommandOptions */

/** @template A @param {Effect.Effect<A, unknown>} effect */
const evidenceIo = (effect) =>
  effect.pipe(Effect.mapError((error) => new HostOperationFailure(error)))

/** @template A @param {string} url @param {EvidenceFetch} fetchImpl @param {AbortSignal | undefined} signal @param {(response: Response) => Effect.Effect<A, HostOperationFailure>} use */
function withEvidenceResponse(url, fetchImpl, signal, use) {
  return Effect.gen(function* () {
    const owner = yield* Effect.acquireRelease(
      Effect.sync(() => ({
        closed: false,
        response: /** @type {Response | undefined} */ (undefined),
      })),
      (owned) =>
        Effect.sync(() => {
          owned.closed = true
          if (owned.response?.body && !owned.response.body.locked)
            void owned.response.body.cancel().catch(() => {})
        })
    )
    const response = yield* evidenceIo(
      untilInterruptedEffect(
        () =>
          fetchImpl(url, { signal }).then((received) => {
            if (owner.closed && received.body && !received.body.locked)
              void received.body.cancel().catch(() => {})
            else owner.response = received
            return received
          }),
        signal
      )
    )
    return yield* use(response)
  }).pipe(Effect.scoped)
}

export const REGISTRY = 'https://registry.npmjs.org'
const ROOT = resolve(fileURLToPath(new URL('../..', import.meta.url)))
const MANIFESTS = ['package.json', 'apps/web/package.json', 'apps/desktop-electrobun/package.json']
/** @type {('dependencies' | 'devDependencies' | 'peerDependencies' | 'optionalDependencies')[]} */
const DEPENDENCY_FIELDS = [
  'dependencies',
  'devDependencies',
  'peerDependencies',
  'optionalDependencies',
]
const EXACT_VERSION = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/
const SHA512_INTEGRITY = /^sha512-[A-Za-z0-9+/]{86}==$/
const MAX_TARBALL_BYTES = 64 * 1024 * 1024
const MARKER = '// x-release-please-version'
const WEB_WORKSPACE = { path: 'apps/web', name: '@cortana/web' }
const NOTICE_HEADER = /^# (@adea-ai\/[a-z0-9-]+) (\S+) published (\S+)$/gm
// The gate in scripts/checks/check-provenance.mjs exempts the reproduced notices from its path
// check between these two markers, so a regeneration has to keep both of them (cortana#215).
const VERBATIM_BEGIN = '--- BEGIN VERBATIM UPSTREAM NOTICES ---'
const VERBATIM_END = '--- END VERBATIM UPSTREAM NOTICES ---'
const RECEIPT = 'scripts/release/release-package-pins.json'
const PINNED_PACKAGES = ['@adea-ai/app-framework', '@adea-ai/app-framework-release-tools']

/** The single exact version the workspace manifests declare for a package. */
/** @param {string} name @param {Manifests} manifests */
export function declaredVersion(name, manifests) {
  const specs = new Set()
  for (const manifest of Object.values(manifests))
    for (const field of DEPENDENCY_FIELDS) {
      const spec = manifest?.[field]?.[name]
      if (spec !== undefined) specs.add(String(spec))
    }
  if (specs.size === 0) throw new Error(`No workspace manifest declares ${name}`)
  if (specs.size > 1)
    throw new Error(`Workspace manifests disagree on ${name}: ${[...specs].join(', ')}`)
  const [spec] = specs
  if (!EXACT_VERSION.test(spec))
    throw new Error(`${name} is not pinned to an exact version: ${spec}`)
  return spec
}

/** @param {string} name @param {string} version */
export function tarballUrl(name, version) {
  const base = name.startsWith('@') ? name.slice(name.indexOf('/') + 1) : name
  return `${REGISTRY}/${name}/-/${base}-${version}.tgz`
}

/** Every regular file in a decompressed tar archive, by path. */
/** @param {Uint8Array} tar */
export function readTar(tar) {
  const decoder = new TextDecoder()
  /** @param {number} start @param {number} length @param {number} offset */
  const field = (start, length, offset) =>
    decoder.decode(tar.subarray(offset + start, offset + start + length)).replace(/\0.*$/s, '')
  const files = new Map()
  let offset = 0
  while (offset + 512 <= tar.length) {
    if (tar.subarray(offset, offset + 512).every((byte) => byte === 0)) break
    const name = field(0, 100, offset)
    const prefix = field(345, 155, offset)
    const size = Number.parseInt(field(124, 12, offset).trim() || '0', 8)
    const type = field(156, 1, offset)
    if (!Number.isFinite(size) || size < 0) throw new Error('Corrupt tar header')
    const body = offset + 512
    if (body + size > tar.length) throw new Error('Truncated tar archive')
    if (type === '' || type === '0')
      files.set(prefix ? `${prefix}/${name}` : name, tar.subarray(body, body + size))
    offset = body + Math.ceil(size / 512) * 512
  }
  return files
}

/** One verified published archive: its integrity and its files. */
/** @param {string} name @param {string} version @param {EvidenceFetch} fetchImpl @param {AbortSignal | undefined} signal */
function verifiedArchiveEffect(name, version, fetchImpl, signal) {
  return Effect.gen(function* () {
    const metadata = yield* withEvidenceResponse(
      `${REGISTRY}/${name.replace('/', '%2f')}`,
      fetchImpl,
      signal,
      (meta) =>
        Effect.gen(function* () {
          if (!meta.ok) throw new Error(`${name}: registry metadata returned HTTP ${meta.status}`)
          return yield* evidenceIo(readBoundedEffect(meta, MAX_TARBALL_BYTES, name, signal))
        })
    )
    const packument = JSON.parse(new TextDecoder().decode(metadata))
    if (packument?.name !== name) throw new Error(`The registry does not list ${name}`)
    const dist = packument.versions?.[version]?.dist
    if (!dist) throw new Error(`${name}@${version} is not published on ${REGISTRY}`)
    const url = tarballUrl(name, version)
    if (dist.tarball !== url) throw new Error(`${name}@${version} is not served from ${url}`)
    if (typeof dist.integrity !== 'string' || !SHA512_INTEGRITY.test(dist.integrity))
      throw new Error(`${name}@${version} has no sha512 integrity`)
    const bytes = yield* withEvidenceResponse(url, fetchImpl, signal, (response) =>
      Effect.gen(function* () {
        if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`)
        return yield* evidenceIo(
          readBoundedEffect(response, MAX_TARBALL_BYTES, `${name}@${version}`, signal)
        )
      })
    )
    if (bytes.length === 0 || bytes.length > MAX_TARBALL_BYTES)
      throw new Error(`${name}@${version}: unexpected tarball size ${bytes.length}`)
    const actual = `sha512-${createHash('sha512').update(bytes).digest('base64')}`
    if (actual !== dist.integrity)
      throw new Error(
        `${name}@${version}: downloaded bytes ${actual} do not match the registry ${dist.integrity}`
      )
    let files
    try {
      files = readTar(new Uint8Array(gunzipSync(bytes)))
    } catch (error) {
      throw new Error(
        `${name}@${version}: unreadable tarball (${error instanceof Error ? error.message : String(error)})`,
        { cause: error }
      )
    }
    const inner = files.get('package/package.json')
    const identity = inner === undefined ? undefined : JSON.parse(new TextDecoder().decode(inner))
    if (identity?.name !== name || identity?.version !== version)
      throw new Error(
        `${name}@${version}: the archive's package.json names another package or version`
      )
    return { integrity: dist.integrity, files }
  })
}

/** bun.lock with the web workspace's single release marker restored on its declared version. */
/** @param {string} lock @param {string | undefined} webVersion */
export function restoreReleaseMarker(lock, webVersion) {
  const escaped = WEB_WORKSPACE.path.replace(/[/.]/g, '\\$&')
  const block = new RegExp(
    `(^    "${escaped}": \\{\\n      "name": "${WEB_WORKSPACE.name.replace('/', '\\/')}",\\n      "version": ")([^"]+)(",)([^\\n]*)$`,
    'm'
  )
  const match = block.exec(lock)
  if (!match) throw new Error(`bun.lock has no ${WEB_WORKSPACE.path} workspace version line`)
  if (match[2] !== webVersion)
    throw new Error(
      `bun.lock locks ${WEB_WORKSPACE.path} at ${match[2]}, but its package.json says ${webVersion}`
    )
  const fixed = lock.replace(block, `$1$2$3 ${MARKER}`)
  if (fixed.split(MARKER).length - 1 !== 1)
    throw new Error('bun.lock must carry exactly one x-release-please-version marker')
  return fixed
}

/** NOTICE with each published section rebuilt from its verified archive file. */
/** @param {string} notice @param {Manifests} manifests @param {ArchiveEffect} archive */
function regenerateNoticeEffect(notice, manifests, archive) {
  return Effect.gen(function* () {
    const headers = [...notice.matchAll(NOTICE_HEADER)]
    if (headers.length === 0) throw new Error('NOTICE has no published package sections')
    // Everything from the end marker on belongs to the file, not to the reproduced region.
    const endMarker = notice.indexOf(VERBATIM_END)
    if (notice.includes(VERBATIM_BEGIN) && endMarker === -1)
      throw new Error('NOTICE opens the verbatim notice region without closing it')
    const regionEnd = endMarker === -1 ? notice.length : endMarker
    let out = notice.slice(0, headers[0].index)
    for (const [index, header] of headers.entries()) {
      const [, name, , file] = header
      const version = declaredVersion(name, manifests)
      const { files } = yield* archive(name, version)
      const body = files.get(`package/${file}`)
      if (body === undefined) throw new Error(`${name}@${version} does not publish ${file}`)
      const end = index + 1 < headers.length ? headers[index + 1].index : regionEnd
      const old = notice.slice(header.index + header[0].length, end)
      // Keep the blank lines that separate this section from the next one exactly as they are.
      const gap = index + 1 < headers.length ? (/\n*$/.exec(old)?.[0] ?? '') : ''
      const text = new TextDecoder().decode(body).replace(/\n+$/, '')
      out += `# ${name} ${version} published ${file}\n\n${text}\n${gap.length > 1 ? gap.slice(1) : ''}`
      if (index + 1 === headers.length) {
        if (!out.endsWith('\n')) out += '\n'
        if (endMarker !== -1) out += `\n${VERBATIM_END}\n`
      }
    }
    return out
  })
}

/** Independent receipts for the declared releases, derived only from verified archives. */
/** @param {Manifests} manifests @param {ArchiveEffect} archive */
function verifiedPinsEffect(manifests, archive) {
  return Effect.gen(function* () {
    /** @type {Record<string, {version: string, integrity: string}>} */
    const pins = {}
    for (const name of PINNED_PACKAGES) {
      const version = declaredVersion(name, manifests)
      const { integrity } = yield* archive(name, version)
      pins[name] = { version, integrity }
    }
    return `${JSON.stringify(pins, null, 2)}\n`
  })
}

/** Every file this script owns, as it should read for the declared versions. */
/** @param {(path: string) => Effect.Effect<string, HostOperationFailure>} read @param {EvidenceFetch} fetchImpl @param {AbortSignal | undefined} signal */
function syncEvidenceEffect(read, fetchImpl, signal) {
  return Effect.gen(function* () {
    requireEvidence(signal)
    /** @type {Manifests} */
    const manifests = {}
    for (const path of MANIFESTS) manifests[path] = JSON.parse(yield* read(path))
    /** @type {Map<string, Effect.Effect<VerifiedArchive, HostOperationFailure>>} */
    const cache = new Map()
    /** @type {ArchiveEffect} */
    const archive = (name, version) =>
      Effect.gen(function* () {
        const key = `${name}@${version}`
        let cached = cache.get(key)
        if (!cached) {
          cached = yield* Effect.cached(verifiedArchiveEffect(name, version, fetchImpl, signal))
          cache.set(key, cached)
        }
        return yield* cached
      })
    return {
      'bun.lock': restoreReleaseMarker(
        yield* read('bun.lock'),
        manifests['apps/web/package.json'].version
      ),
      NOTICE: yield* regenerateNoticeEffect(yield* read('NOTICE'), manifests, archive),
      [RECEIPT]: yield* verifiedPinsEffect(manifests, archive),
    }
  })
}

/** @param {string[]} argv @param {EvidenceCommandOptions} [options] */
function runEvidenceCommandEffect(argv, options = {}) {
  return Effect.gen(function* () {
    const { root = ROOT, fetchImpl = fetch, write = writeFile, signal } = options

    requireEvidence(signal)
    /** @param {string} path */
    const read = (path) => hostNative(() => readFile(resolve(root, path), 'utf8'))
    const check = argv.includes('--check')
    if (argv.some((arg) => arg !== '--check')) {
      console.error('usage: node scripts/release/sync-dependency-evidence.mjs [--check]')
      return 2
    }
    const next = /** @type {Record<string, string>} */ (
      yield* syncEvidenceEffect(read, fetchImpl, signal)
    )
    requireEvidence(signal)
    /** @type {string[]} */
    const stale = []
    for (const path of Object.keys(next)) if (next[path] !== (yield* read(path))) stale.push(path)
    requireEvidence(signal)
    if (stale.length === 0) {
      console.log('Dependency release evidence matches the declared, published versions.')
      return 0
    }
    if (check) {
      console.error(`Stale dependency release evidence: ${stale.join(', ')}`)
      console.error('Run: node scripts/release/sync-dependency-evidence.mjs')
      return 1
    }
    // Once started, complete this write set as before. A cancellation cannot leave
    // the lock, notice and integrity receipts at different versions.
    yield* Effect.gen(function* () {
      for (const path of stale)
        yield* hostNative(async () => {
          await write(resolve(root, path), next[path])
        })
    }).pipe(Effect.uninterruptible)
    requireEvidence(signal)
    console.log(`Updated from verified registry bytes: ${stale.join(', ')}`)
    return 0
  })
}

/** @param {string} name @param {string} version @param {EvidenceFetch} fetchImpl @param {AbortSignal} [signal] */
export function verifiedArchive(name, version, fetchImpl, signal) {
  return runHostOperation(verifiedArchiveEffect(name, version, fetchImpl, signal))
}
/** @param {string} notice @param {Manifests} manifests @param {ArchivePort} archive */
export function regenerateNotice(notice, manifests, archive) {
  return runHostOperation(
    regenerateNoticeEffect(notice, manifests, (name, version) =>
      hostIo(() => archive(name, version))
    )
  )
}
/** @param {Manifests} manifests @param {ArchivePort} archive */
export function verifiedPins(manifests, archive) {
  return runHostOperation(
    verifiedPinsEffect(manifests, (name, version) => hostIo(() => archive(name, version)))
  )
}
/** @param {(path: string) => string} read @param {EvidenceFetch} fetchImpl @param {AbortSignal} [signal] */
export function syncEvidence(read, fetchImpl, signal) {
  return runHostOperation(
    syncEvidenceEffect((path) => hostSync(() => read(path)), fetchImpl, signal)
  )
}
/** @param {string[]} argv @param {EvidenceCommandOptions} [options] */
export function runEvidenceCommand(argv, options) {
  return runHostOperation(runEvidenceCommandEffect(argv, options))
}
