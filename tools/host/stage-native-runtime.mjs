import { createHash } from 'node:crypto'
import { lstat, mkdir, mkdtemp, open, rename, rm } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { Effect } from 'effect'
import {
  HostOperationFailure,
  hostNative,
  hostSync,
  runHostOperation,
  timeoutPreservingDefects,
} from './operation-effect.mjs'
import { publicationReader, withPublicationResponse } from './publication-http.mjs'

/** @typedef {{name: string, url: string, size_bytes: number, sha256: string}} ArchivePin */
/** @typedef {(input: string, init: RequestInit) => Promise<Response>} ArchiveFetch */
/** @typedef {{fetchArchive?: ArchiveFetch, signal?: AbortSignal}} NativeRuntimeOptions */
const redirectHosts = new Set([
  'github.com',
  'release-assets.githubusercontent.com',
  'objects.githubusercontent.com',
])

/** @param {string} path @param {ArchivePin} pin */
function verifiedEffect(path, pin) {
  return Effect.gen(function* () {
    const metadata = yield* hostNative(() => lstat(path)).pipe(
      Effect.catch((failure) =>
        /** @type {NodeJS.ErrnoException} */ (failure.original)?.code === 'ENOENT'
          ? Effect.succeed(undefined)
          : Effect.fail(failure)
      )
    )
    if (!metadata?.isFile() || metadata.size !== pin.size_bytes) return false
    return yield* Effect.scoped(
      Effect.gen(function* () {
        const file = yield* Effect.acquireRelease(
          hostNative(() => open(path, 'r')),
          (owned) => Effect.promise(() => owned.close())
        )
        const hash = createHash('sha256')
        const buffer = Buffer.alloc(64 * 1024)
        let total = 0
        while (true) {
          const { bytesRead } = yield* hostNative(() => file.read(buffer, 0, buffer.length, null))
          if (!bytesRead) break
          total += bytesRead
          if (total > pin.size_bytes) return false
          hash.update(buffer.subarray(0, bytesRead))
        }
        return total === pin.size_bytes && hash.digest('hex') === pin.sha256
      })
    )
  })
}

/** @param {ArchivePin} pin @param {string} path @param {ArchiveFetch} fetchArchive */
function downloadEffect(pin, path, fetchArchive) {
  const download = Effect.gen(function* () {
    let url = pin.url
    for (let redirects = 0; redirects <= 5; redirects++) {
      const result = yield* withPublicationResponse(
        url,
        { redirect: 'manual', credentials: 'omit' },
        (response) =>
          Effect.gen(function* () {
            if ([301, 302, 303, 307, 308].includes(response.status)) {
              const location = response.headers.get('location')
              if (redirects === 5 || !location)
                return yield* hostSync(() => {
                  throw new Error('Invalid native runtime archive redirect')
                })
              const next = yield* hostSync(() => new URL(location, url))
              if (
                next.protocol !== 'https:' ||
                next.username ||
                next.password ||
                next.port ||
                !redirectHosts.has(next.hostname)
              )
                return yield* hostSync(() => {
                  throw new Error('Unexpected native runtime archive redirect host')
                })
              return next.href
            }
            if (response.status !== 200 || !response.body)
              return yield* hostSync(() => {
                throw new Error(`Native runtime download failed (HTTP ${response.status})`)
              })
            const reader = yield* publicationReader(response.body)
            const file = yield* Effect.acquireRelease(
              hostNative(() => open(path, 'wx', 0o644)),
              (owned) => Effect.promise(() => owned.close())
            )
            let total = 0
            while (true) {
              const { value, done } = yield* Effect.tryPromise({
                try: () => reader.read(),
                catch: (error) => new HostOperationFailure(error),
              })
              if (done) break
              total += value.byteLength
              if (total > pin.size_bytes)
                return yield* hostSync(() => {
                  throw new Error('Native runtime download exceeds its pin')
                })
              yield* hostNative(() => file.writeFile(value))
            }
            return null
          }),
        { fetchImpl: fetchArchive, timeoutMs: 120_000 }
      )
      if (result === null) return
      url = result
    }
    return yield* hostSync(() => {
      throw new Error('Native runtime redirect limit exceeded')
    })
  })
  return timeoutPreservingDefects(download, {
    duration: 120_000,
    orElse: () =>
      hostSync(() => {
        throw new Error('Native runtime download timed out')
      }),
  })
}

/** @param {string} output @param {ArchivePin} pin @param {NativeRuntimeOptions} [options] */
export function stageNativeRuntimeEffect(output, pin, options = {}) {
  return Effect.gen(function* () {
    yield* hostNative(() => mkdir(output, { recursive: true }))
    if (!(yield* hostNative(() => lstat(output))).isDirectory())
      return yield* hostSync(() => {
        throw new Error('Invalid runtime bundle directory')
      })
    const destination = join(output, 'llama-runtime.archive')
    if (yield* verifiedEffect(destination, pin)) return destination
    return yield* Effect.scoped(
      Effect.gen(function* () {
        const temporary = yield* Effect.acquireRelease(
          hostNative(() => mkdtemp(join(dirname(output), '.native-runtime-'))),
          (directory) => Effect.promise(() => rm(directory, { force: true, recursive: true }))
        )
        const archive = join(temporary, pin.name)
        yield* downloadEffect(pin, archive, options.fetchArchive ?? fetch)
        if (!(yield* verifiedEffect(archive, pin)))
          return yield* hostSync(() => {
            throw new Error('Native runtime archive checksum mismatch')
          })
        yield* hostNative(() => rename(archive, destination)).pipe(Effect.uninterruptible)
        return destination
      })
    )
  })
}

/** @param {string} output @param {ArchivePin} pin @param {NativeRuntimeOptions | ArchiveFetch} [input] @param {AbortSignal} [signal] */
export async function stageNativeRuntime(output, pin, input = {}, signal) {
  const options = typeof input === 'function' ? { fetchArchive: input, signal } : input
  try {
    return await runHostOperation(stageNativeRuntimeEffect(output, pin, options), {
      signal: options.signal,
    })
  } catch (error) {
    if (
      options.signal?.aborted &&
      error instanceof Error &&
      error.message === 'Host operation interrupted'
    )
      throw new Error('Native runtime staging interrupted', { cause: error })
    throw error
  }
}
