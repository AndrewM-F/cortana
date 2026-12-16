import { readHostBytes } from './operation-effect.mjs'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Effect, Result } from 'effect'
import { runCiProcessEffect } from './ci-process.mjs'
import { hostNative, hostSync, runHostOperation } from './operation-effect.mjs'

/** @typedef {{executable: string, resourceBundles: string[]}} StagedRuntime */
/** @typedef {{root: string, sidecarDirectory: string, signal?: AbortSignal, platform?: string, architecture?: string, env?: NodeJS.ProcessEnv, prepareEnvironmentPlan: (lock: Buffer, derived: string, env: NodeJS.ProcessEnv) => {child: NodeJS.ProcessEnv, security: string, temporary: string, record: string} | undefined, buildArguments: (derived: string) => string[], stage: (options: {binaryDirectory: string, sidecarDirectory: string}) => StagedRuntime, stageEffect?: (options: {binaryDirectory: string, sidecarDirectory: string}) => Effect.Effect<StagedRuntime, import('./operation-effect.mjs').HostOperationFailure>, isBundleMismatch: (error: unknown) => boolean, checkedXcodeVersion: (text: string) => string, bundleMismatchError: (error: Error, text: string) => Error, reviewedLock: string, runProcess?: typeof runCiProcessEffect}} MlxOptions */

/** @param {MlxOptions} options */
function mlxBuildEffect(options) {
  const {
    root,
    sidecarDirectory,
    prepareEnvironmentPlan,
    buildArguments,
    stage,
    isBundleMismatch,
    checkedXcodeVersion,
    bundleMismatchError,
    reviewedLock,
    platform = process.platform,
    architecture = process.arch,
    env = process.env,
    runProcess = runCiProcessEffect,
  } = options
  return Effect.gen(function* () {
    if (platform !== 'darwin' || architecture !== 'arm64') return null
    const packageDirectory = join(root, 'packaging', 'runtimes', 'mlx-embeddings')
    const lockPath = join(packageDirectory, 'Package.resolved')
    const lock = yield* hostNative((signal) => readHostBytes(lockPath, signal))
    return yield* Effect.scoped(
      Effect.gen(function* () {
        const derived = yield* Effect.acquireRelease(
          hostNative(() => mkdtemp(join(tmpdir(), 'cortana-mlx-xcode-'))),
          (directory) => Effect.promise(() => rm(directory, { recursive: true, force: true }))
        )
        const plan = yield* hostSync(() => prepareEnvironmentPlan(lock, derived, env))
        if (plan) {
          yield* hostNative(() => mkdir(plan.security, { recursive: true, mode: 0o700 }))
          yield* hostNative(() => mkdir(plan.temporary, { mode: 0o700 }))
          yield* hostNative(() =>
            writeFile(join(plan.security, 'macros.json'), plan.record, { flag: 'wx', mode: 0o600 })
          )
        }
        const childEnv = plan?.child
        /** @param {string} command @param {string[]} args */
        const versionEffect = (command, args) =>
          Effect.gen(function* () {
            let output = '',
              bytes = 0
            const result = yield* runProcess({
              command,
              args,
              timeoutMs: 5000,
              onChunk: (stream, chunk) => {
                if (stream !== 'stdout') return
                bytes += chunk.length
                if (bytes > 4096) throw new Error('version output exceeded limit')
                output += chunk.toString('utf8')
              },
            })
            return result.code === 0 && !result.error && !result.timedOut ? output : ''
          }).pipe(Effect.catch(() => Effect.succeed('')))
        if (childEnv) {
          const text = yield* versionEffect('/usr/bin/xcodebuild', ['-version'])
          yield* hostSync(() => {
            const version = checkedXcodeVersion(text)
            console.log(`MLX Xcode version: ${version}; lock: ${reviewedLock}`)
          })
        }
        const result = yield* runProcess({
          command: '/usr/bin/xcodebuild',
          args: buildArguments(derived),
          cwd: packageDirectory,
          env: childEnv,
          timeoutMs: Infinity,
          onChunk: (stream, chunk) => {
            ;(stream === 'stdout' ? process.stdout : process.stderr).write(chunk)
          },
        })
        yield* hostSync(() => {
          if (result.error || result.timedOut || result.code !== 0)
            throw new Error('MLX Xcode release build failed')
        })
        const after = yield* hostNative((signal) => readHostBytes(lockPath, signal))
        yield* hostSync(() => {
          if (!after.equals(lock)) throw new Error('MLX build changed its dependency lock')
        })
        const stageOptions = {
          binaryDirectory: join(derived, 'Build', 'Products', 'Release'),
          sidecarDirectory,
        }
        const outcome = yield* Effect.result(
          options.stageEffect
            ? options.stageEffect(stageOptions)
            : hostSync(() => stage(stageOptions)).pipe(Effect.uninterruptible)
        )
        if (Result.isSuccess(outcome)) return outcome.success
        const original = outcome.failure.original
        if (!isBundleMismatch(original))
          return yield* hostSync(() => {
            throw original
          })
        const swift = yield* versionEffect('xcrun', ['swift', '--version'])
        return yield* hostSync(() => {
          throw bundleMismatchError(/** @type {Error} */ (original), swift)
        })
      })
    )
  })
}

/** @param {MlxOptions} options */
export function runMlxBuild(options) {
  return runHostOperation(mlxBuildEffect(options), { signal: options.signal })
}
