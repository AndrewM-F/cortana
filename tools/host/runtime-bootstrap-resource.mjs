import { createHash } from 'node:crypto'
import {
  constants,
  chmodSync,
  closeSync,
  fchmodSync,
  fstatSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  readSync,
  renameSync,
  rmSync,
  unlinkSync,
  writeFileSync,
  writeSync,
} from 'node:fs'
import { join } from 'node:path'
import { Data, Effect } from 'effect'

const MAX_ARCHIVE_BYTES = 512 * 1024 * 1024
/** @typedef {{ name: string, url: string, size_bytes: number, sha256: string }} ArchivePin */
/** @typedef {(input: string, init: RequestInit) => Promise<Response>} ArchiveFetch */
/** @typedef {{platform?: string, arch?: string, fetchArchive?: ArchiveFetch, signal?: AbortSignal}} BootstrapOptions */
/** @typedef {{contract_version?: string, python?: {version?: string, publisher?: string, release_url?: string, distributions?: Record<string, ArchivePin>}}} BootstrapManifest */

class PythonBootstrapError extends Data.TaggedError('PythonBootstrapError') {
  /** @param {string} message @param {unknown} [cause] */
  constructor(message, cause) {
    super({ message, cause })
  }
}

/** @param {unknown} cause */
function bootstrapError(cause) {
  return cause instanceof PythonBootstrapError
    ? cause
    : new PythonBootstrapError(cause instanceof Error ? cause.message : String(cause), cause)
}

/** @template A @param {() => A} operation */
function bootstrapOperation(operation) {
  return Effect.try({ try: operation, catch: bootstrapError })
}

/** @type {Record<string, readonly [string, string]>} */
const TARGETS = {
  'darwin/arm64': ['macos-aarch64', 'aarch64-apple-darwin'],
  'darwin/x64': ['macos-x86_64', 'x86_64-apple-darwin'],
  'linux/arm64': ['linux-aarch64', 'aarch64-unknown-linux-gnu'],
  'linux/x64': ['linux-x86_64', 'x86_64-unknown-linux-gnu'],
  'win32/x64': ['windows-x86_64', 'x86_64-pc-windows-msvc'],
}

/** @param {BootstrapManifest} manifest @param {string} [platform] @param {string} [arch] */
export function selectPythonBootstrap(manifest, platform = process.platform, arch = process.arch) {
  const target = TARGETS[`${platform}/${arch}`]
  if (!target) throw new Error('Python bootstrap is unavailable for this Desktop target')
  const distribution = manifest?.python
  const match = /^3\.11\.\d+\+(\d{8})$/.exec(distribution?.version ?? '')
  if (
    manifest?.contract_version !== 'cortana.python-runtime-distributions.v1' ||
    distribution?.publisher !== 'astral-sh/python-build-standalone' ||
    !match ||
    distribution.release_url !==
      `https://github.com/astral-sh/python-build-standalone/releases/tag/${match[1]}`
  ) {
    throw new Error('Invalid Python bootstrap publisher or release')
  }
  const pin = distribution.distributions?.[target[0]]
  const name = `cpython-${distribution.version}-${target[1]}-install_only.tar.gz`
  const url = `https://github.com/astral-sh/python-build-standalone/releases/download/${match[1]}/${name.replace('+', '%2B')}`
  if (
    pin?.name !== name ||
    pin.url !== url ||
    !Number.isSafeInteger(pin.size_bytes) ||
    pin.size_bytes <= 0 ||
    pin.size_bytes > MAX_ARCHIVE_BYTES ||
    !/^[a-f0-9]{64}$/.test(pin.sha256)
  ) {
    throw new Error('Invalid Python bootstrap archive pin')
  }
  return Object.freeze({
    platform: target[0],
    version: distribution.version,
    archive: Object.freeze({ name, url, size_bytes: pin.size_bytes, sha256: pin.sha256 }),
  })
}

/** @param {string} source @param {string | undefined} destination @param {ArchivePin} pin */
function copyPinnedArchive(source, destination, pin) {
  const metadata = lstatSync(source)
  if (!metadata.isFile() || metadata.isSymbolicLink() || metadata.size !== pin.size_bytes) {
    throw new Error('Python bootstrap archive is not a matching regular file')
  }
  const input = openSync(
    source,
    constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0)
  )
  /** @type {number | undefined} */
  let output
  try {
    const opened = fstatSync(input)
    if (!opened.isFile() || opened.size !== pin.size_bytes)
      throw new Error('Python bootstrap archive changed before verification')
    if (destination) output = openSync(destination, 'wx', 0o600)
    const hash = createHash('sha256')
    const buffer = Buffer.alloc(64 * 1024)
    let total = 0
    for (;;) {
      const length = readSync(input, buffer, 0, buffer.length, null)
      if (length === 0) break
      total += length
      if (total > pin.size_bytes) throw new Error('Python bootstrap archive exceeds its pin')
      hash.update(buffer.subarray(0, length))
      if (output !== undefined) {
        let written = 0
        while (written < length) {
          const count = writeSync(output, buffer, written, length - written)
          if (count === 0) throw new Error('Python bootstrap archive write did not progress')
          written += count
        }
      }
    }
    if (total !== pin.size_bytes || hash.digest('hex') !== pin.sha256)
      throw new Error('Python bootstrap archive checksum mismatch')
    if (output !== undefined) fchmodSync(output, 0o644)
  } catch (error) {
    if (output !== undefined) {
      closeSync(output)
      output = undefined
      if (destination) unlinkSync(destination)
    }
    throw error
  } finally {
    closeSync(input)
    if (output !== undefined) closeSync(output)
  }
}

/** @param {string} root @param {string | undefined} platform @param {string | undefined} arch */
function readSelection(root, platform, arch) {
  const path = join(root, 'packaging/runtimes/python/distributions-v1.json')
  const metadata = lstatSync(path)
  if (!metadata.isFile() || metadata.isSymbolicLink() || metadata.size > 1024 * 1024)
    throw new Error('Invalid Python bootstrap manifest file')
  return selectPythonBootstrap(JSON.parse(readFileSync(path, 'utf8')), platform, arch)
}

/** @param {ReadableStream<Uint8Array> | null} body */
function cancelBody(body) {
  // An external stream may never settle its cancellation callback.
  void body?.cancel().catch(() => {})
}

/** @param {string} url @param {ArchiveFetch} fetchArchive @param {AbortSignal} lifetime */
function fetchArchiveResponse(url, fetchArchive, lifetime) {
  return Effect.gen(function* () {
    const owner = yield* Effect.acquireRelease(
      Effect.sync(() => ({
        response: /** @type {Response | undefined} */ (undefined),
        released: false,
      })),
      (owned) =>
        Effect.sync(() => {
          owned.released = true
          cancelBody(owned.response?.body ?? null)
        })
    )
    return yield* Effect.tryPromise({
      try: (signal) => {
        const requestSignal = AbortSignal.any([signal, lifetime])
        return fetchArchive(url, {
          redirect: 'manual',
          signal: requestSignal,
          credentials: 'omit',
        }).then((response) => {
          if (owner.released || requestSignal.aborted) {
            cancelBody(response.body)
            throw new PythonBootstrapError('Python bootstrap download interrupted')
          }
          owner.response = response
          return response
        })
      },
      catch: bootstrapError,
    })
  })
}

/** @param {string} root @param {BootstrapOptions} [options] */
export function ensurePythonBootstrapArchiveEffect(
  root,
  { platform = process.platform, arch = process.arch, fetchArchive = fetch, signal } = {}
) {
  return Effect.gen(function* () {
    if (signal?.aborted)
      return yield* new PythonBootstrapError('Python bootstrap download interrupted')
    const { archive: pin } = yield* bootstrapOperation(() => readSelection(root, platform, arch))
    const cache = join(root, 'apps/desktop-electrobun/build/runtime-bootstrap-cache')
    yield* bootstrapOperation(() => {
      mkdirSync(cache, { recursive: true, mode: 0o700 })
      if (!lstatSync(cache).isDirectory() || lstatSync(cache).isSymbolicLink())
        throw new PythonBootstrapError('Invalid Python bootstrap cache directory')
    })
    const destination = join(cache, `${pin.sha256}.tar.gz`)
    if (yield* bootstrapOperation(() => existsSync(destination))) {
      yield* bootstrapOperation(() => copyPinnedArchive(destination, undefined, pin))
      return destination
    }
    return yield* Effect.timeoutOrElse(
      Effect.scoped(
        Effect.gen(function* () {
          const controller = yield* Effect.acquireRelease(
            Effect.sync(() => new AbortController()),
            (owned) => Effect.sync(() => owned.abort())
          )
          const temporary = yield* Effect.acquireRelease(
            bootstrapOperation(() => mkdtempSync(join(cache, '.download-'))),
            (directory) => Effect.sync(() => rmSync(directory, { recursive: true, force: true }))
          )
          const archive = join(temporary, 'archive')
          let url = pin.url
          /** @type {Response | undefined} */
          let response
          for (let redirects = 0; redirects <= 5; redirects++) {
            response = yield* fetchArchiveResponse(url, fetchArchive, controller.signal)
            if (![301, 302, 303, 307, 308].includes(response.status)) break
            yield* Effect.sync(() => cancelBody(response?.body ?? null))
            const location = response.headers.get('location')
            if (!location || redirects === 5)
              return yield* new PythonBootstrapError('Invalid Python bootstrap redirect')
            const next = yield* bootstrapOperation(() => new URL(location, url))
            if (
              next.protocol !== 'https:' ||
              next.username ||
              next.password ||
              next.port ||
              ![
                'github.com',
                'release-assets.githubusercontent.com',
                'objects.githubusercontent.com',
              ].includes(next.hostname)
            )
              return yield* new PythonBootstrapError('Invalid Python bootstrap redirect host')
            url = next.href
          }
          if (response?.status !== 200 || !response.body)
            return yield* new PythonBootstrapError('Python bootstrap download failed')
          const body = response.body
          const reader = yield* Effect.acquireRelease(
            bootstrapOperation(() => body.getReader()),
            (owned) =>
              Effect.sync(() => {
                void owned.cancel().catch(() => {})
                owned.releaseLock()
              })
          )
          const output = yield* Effect.acquireRelease(
            bootstrapOperation(() => ({
              descriptor: openSync(archive, 'wx', 0o600),
              closed: false,
            })),
            (owned) =>
              Effect.sync(() => {
                if (!owned.closed) closeSync(owned.descriptor)
              })
          )
          const hash = createHash('sha256')
          let total = 0
          for (;;) {
            const { value, done } = yield* Effect.tryPromise({
              try: () => reader.read(),
              catch: bootstrapError,
            })
            if (done) break
            total += value.byteLength
            if (total > pin.size_bytes)
              return yield* new PythonBootstrapError('Python bootstrap download exceeds its pin')
            yield* bootstrapOperation(() => {
              hash.update(value)
              let offset = 0
              while (offset < value.byteLength) {
                const count = writeSync(output.descriptor, value, offset, value.byteLength - offset)
                if (!count)
                  throw new PythonBootstrapError('Python bootstrap download write did not progress')
                offset += count
              }
            })
          }
          if (total !== pin.size_bytes || hash.digest('hex') !== pin.sha256)
            return yield* new PythonBootstrapError('Python bootstrap download checksum mismatch')
          yield* bootstrapOperation(() => {
            if (signal?.aborted)
              throw new PythonBootstrapError('Python bootstrap download interrupted')
            closeSync(output.descriptor)
            output.closed = true
            renameSync(archive, destination)
          })
          return destination
        })
      ),
      {
        duration: 120_000,
        orElse: () => Effect.fail(new PythonBootstrapError('Python bootstrap download timed out')),
      }
    )
  })
}

/** @param {string} root @param {BootstrapOptions} [options] */
export async function ensurePythonBootstrapArchive(root, options = {}) {
  try {
    return await Effect.runPromise(ensurePythonBootstrapArchiveEffect(root, options), {
      signal: options.signal,
    })
  } catch (error) {
    if (options.signal?.aborted)
      throw new PythonBootstrapError('Python bootstrap download interrupted', error)
    throw error
  }
}

/** @param {string} root @param {string} staging @param {string} archive @param {string} [platform] @param {string} [arch] */
export function copyPythonBootstrapResource(
  root,
  staging,
  archive,
  platform = process.platform,
  arch = process.arch
) {
  const selection = readSelection(root, platform, arch)
  const destination = join(staging, 'runtime-bootstrap')
  mkdirSync(destination, { mode: 0o755 })
  chmodSync(destination, 0o755)
  copyPinnedArchive(archive, join(destination, selection.archive.name), selection.archive)
  writeFileSync(
    join(destination, 'manifest.json'),
    `${JSON.stringify({ contract_version: 'cortana.runtime-bootstrap-resource.v1', ...selection }, null, 2)}\n`,
    { flag: 'wx', mode: 0o644 }
  )
  chmodSync(join(destination, 'manifest.json'), 0o644)
  return {
    archive: join('runtime-bootstrap', selection.archive.name),
    platform: selection.platform,
  }
}
