import { constants } from 'node:fs'
import {
  chmod,
  lstat,
  mkdir,
  mkdtemp,
  open,
  readdir,
  rename,
  rm,
  writeFile,
} from 'node:fs/promises'
import { dirname, join, relative } from 'node:path'
import { Effect } from 'effect'
import { hostNative, hostSync } from './operation-effect.mjs'
import { inspectPrivacyEffect } from './mlx-privacy.mjs'

/** @typedef {{path: string, bytes: number, executable: boolean}} SourceFile */
/** @typedef {{path: string, data: Buffer}} PrivacyFile */
/** @typedef {{binaryDirectory: string, sidecarDirectory: string, contract: typeof import('../../scripts/release/stage-mlx-runtime.mjs').mlxStagingContract}} StageOptions */

/** @param {SourceFile} source @param {string} target */
function copyRegularFile(source, target) {
  return Effect.scoped(
    Effect.gen(function* () {
      const input = yield* Effect.acquireRelease(
        hostNative(() =>
          open(
            source.path,
            constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0)
          )
        ),
        (file) => Effect.promise(() => file.close())
      )
      const metadata = yield* hostNative(() => input.stat())
      if (!metadata.isFile() || metadata.size !== source.bytes)
        return yield* hostSync(() => {
          throw new Error('MLX build file changed')
        })
      const mode = source.executable ? 0o755 : 0o644
      const output = yield* Effect.acquireRelease(
        hostNative(() => open(target, 'wx', mode)),
        (file) => Effect.promise(() => file.close())
      )
      const buffer = Buffer.alloc(64 * 1024)
      let copied = 0
      while (true) {
        const { bytesRead } = yield* hostNative(() => input.read(buffer, 0, buffer.length, null))
        if (!bytesRead) break
        copied += bytesRead
        if (copied > source.bytes)
          return yield* hostSync(() => {
            throw new Error('MLX build file changed')
          })
        let written = 0
        while (written < bytesRead) {
          const result = yield* hostNative(() =>
            output.write(buffer, written, bytesRead - written, null)
          )
          if (!result.bytesWritten)
            return yield* hostSync(() => {
              throw new Error('Unable to write MLX runtime file')
            })
          written += result.bytesWritten
        }
      }
      if (copied !== source.bytes)
        return yield* hostSync(() => {
          throw new Error('MLX build file changed')
        })
      yield* hostNative(() => output.chmod(mode))
    })
  )
}

/** @param {string} path @returns {Effect.Effect<void, import('./operation-effect.mjs').HostOperationFailure>} */
function normalizeDirectories(path) {
  return Effect.gen(function* () {
    const entries = yield* hostNative(() => readdir(path, { withFileTypes: true }))
    for (const entry of entries)
      if (entry.isDirectory()) yield* normalizeDirectories(join(path, entry.name))
    yield* hostNative(() => chmod(path, 0o755))
  })
}

/** @param {string} path */
function existing(path) {
  return hostNative(() => lstat(path)).pipe(
    Effect.catch((failure) =>
      /** @type {NodeJS.ErrnoException} */ (failure.original)?.code === 'ENOENT'
        ? Effect.succeed(undefined)
        : Effect.fail(failure)
    )
  )
}

/** @param {StageOptions} options */
export function stageBuiltMlxRuntimeEffect({ binaryDirectory, sidecarDirectory, contract }) {
  return Effect.gen(function* () {
    /** @type {SourceFile[]} */ const files = []
    /** @type {PrivacyFile[]} */ const privacy = []
    let totalBytes = 0
    let entries = 0
    /** @param {string} path @param {number} depth @returns {Effect.Effect<void, import('./operation-effect.mjs').HostOperationFailure>} */
    const inspect = (path, depth) =>
      Effect.gen(function* () {
        const metadata = yield* hostNative(() => lstat(path))
        if (++entries > contract.maxEntries || depth > 16 || metadata.isSymbolicLink())
          return yield* hostSync(() => {
            throw new Error('MLX runtime resources must be bounded regular files and directories')
          })
        if (metadata.isDirectory()) {
          for (const name of yield* hostNative(() => readdir(path)))
            yield* inspect(join(path, name), depth + 1)
        } else if (metadata.isFile()) {
          totalBytes += metadata.size
          if (totalBytes > contract.maxBytes)
            return yield* hostSync(() => {
              throw new Error('MLX runtime resource size exceeds its limit')
            })
          files.push({ path, bytes: metadata.size, executable: depth === 0 })
        } else
          return yield* hostSync(() => {
            throw new Error('MLX runtime resources must be regular files and directories')
          })
      })
    if (!(yield* hostNative(() => lstat(binaryDirectory))).isDirectory())
      return yield* hostSync(() => {
        throw new Error('Invalid MLX build directory')
      })
    const executable = join(binaryDirectory, 'mlx-embeddings')
    if (!(yield* hostNative(() => lstat(executable))).isFile())
      return yield* hostSync(() => {
        throw new Error('MLX executable must be a regular file')
      })
    yield* inspect(executable, 0)
    const bundles = (yield* hostNative(() => readdir(binaryDirectory)))
      .filter((name) => name.endsWith('.bundle'))
      .toSorted()
    const missing = contract.requiredBundles.filter((name) => !bundles.includes(name))
    /** @type {string[]} */ const unexpected = []
    for (const bundle of bundles) {
      const path = join(binaryDirectory, bundle)
      if (contract.requiredBundles.includes(bundle)) {
        if (!(yield* hostNative(() => lstat(path))).isDirectory())
          return yield* hostSync(() => {
            throw new Error('Invalid MLX runtime resource bundle')
          })
        yield* inspect(path, 0)
      } else if (contract.optionalPrivacyBundles.has(bundle)) {
        const checked = yield* inspectPrivacyEffect(path, contract).pipe(
          Effect.catch(() => Effect.succeed(undefined))
        )
        if (checked) privacy.push(...checked)
        else unexpected.push(bundle)
      } else unexpected.push(bundle)
    }
    if (missing.length || unexpected.length) {
      const detail = [
        missing.length ? `missing ${missing.join(', ')}` : '',
        unexpected.length
          ? `unexpected ${unexpected.slice(0, 24).map(contract.safeBundleName).join(', ')}`
          : '',
      ]
        .filter(Boolean)
        .join('; ')
      return yield* hostSync(() => {
        throw contract.bundleSetMismatch(
          `MLX runtime resource bundle set does not match the pinned package (${detail})`
        )
      })
    }
    const metal = join(
      binaryDirectory,
      'mlx-swift_Cmlx.bundle',
      'Contents',
      'Resources',
      'default.metallib'
    )
    if (!files.some((file) => file.path === metal && file.bytes > 0))
      return yield* hostSync(() => {
        throw new Error('MLX runtime is missing its compiled Metal library')
      })
    yield* hostNative(() => mkdir(sidecarDirectory, { recursive: true }))
    const sidecars = yield* hostNative(() => lstat(sidecarDirectory))
    if (!sidecars.isDirectory() || sidecars.isSymbolicLink())
      return yield* hostSync(() => {
        throw new Error('Invalid sidecar directory')
      })
    const destination = join(sidecarDirectory, 'mlx')
    const previousDestination = yield* existing(destination)
    if (previousDestination && !previousDestination.isDirectory())
      return yield* hostSync(() => {
        throw new Error('Invalid staged MLX runtime directory')
      })
    return yield* Effect.scoped(
      Effect.gen(function* () {
        const owner = yield* Effect.acquireRelease(
          hostNative(async () => ({
            staging: /** @type {string | null} */ (
              await mkdtemp(join(sidecarDirectory, '.mlx-staging-'))
            ),
            previous: /** @type {string | null} */ (null),
          })),
          (state) =>
            Effect.promise(async () => {
              if (state.staging) await rm(state.staging, { recursive: true, force: true })
              if (state.previous) await rm(state.previous, { recursive: true, force: true })
            })
        )
        const staging = /** @type {string} */ (owner.staging)
        for (const file of files) {
          const target = join(staging, relative(binaryDirectory, file.path))
          yield* hostNative(() => mkdir(dirname(target), { recursive: true }))
          yield* copyRegularFile(file, target)
        }
        for (const file of privacy) {
          const target = join(staging, relative(binaryDirectory, file.path))
          yield* hostNative(() => mkdir(dirname(target), { recursive: true }))
          yield* hostNative(() => writeFile(target, file.data, { flag: 'wx', mode: 0o644 }))
          yield* hostNative(() => chmod(target, 0o644))
        }
        yield* normalizeDirectories(staging)
        yield* Effect.gen(function* () {
          if (yield* existing(destination)) {
            const previous = `${staging}.previous`
            yield* hostNative(() => rename(destination, previous))
            owner.previous = previous
          }
          yield* hostNative(() => rename(staging, destination)).pipe(
            Effect.catch((failure) =>
              Effect.gen(function* () {
                const previous = owner.previous
                owner.previous = null
                if (previous) yield* hostNative(() => rename(previous, destination))
                return yield* Effect.fail(failure)
              })
            )
          )
          owner.staging = null
        }).pipe(Effect.uninterruptible)
        return { executable: join(destination, 'mlx-embeddings'), resourceBundles: bundles }
      })
    )
  })
}
