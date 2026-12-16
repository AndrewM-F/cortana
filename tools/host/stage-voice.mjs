import { lstat, mkdir, mkdtemp, readFile, rename, rm, writeFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { Effect, Exit } from 'effect'
import { runCiProcessEffect } from './ci-process.mjs'
import { hostNative, hostSync, runHostOperation } from './operation-effect.mjs'

/** @typedef {{script: string, appRoot: string, outDir: string, cacheDir: string, mode: 'release' | 'development', signal?: AbortSignal, rename?: typeof rename}} Options */
/** @param {Options} options */
export function stageVoice(options) {
  const move = options.rename ?? rename
  const program = Effect.scoped(
    Effect.gen(function* () {
      const parent = dirname(options.outDir)
      yield* hostNative(() => mkdir(parent, { recursive: true }))
      let preserveScratch = false
      const scratch = yield* Effect.acquireRelease(
        hostNative(() => mkdtemp(join(parent, '.voice-stage-'))),
        (path) =>
          preserveScratch
            ? Effect.void
            : Effect.promise(() => rm(path, { recursive: true, force: true }))
      )
      const staged = join(scratch, 'output')
      const resultPath = join(scratch, 'result.json')
      const result = yield* runCiProcessEffect({
        command: process.execPath,
        args: [
          options.script,
          JSON.stringify({
            ...options,
            signal: undefined,
            rename: undefined,
            outDir: staged,
            resultPath,
          }),
        ],
        timeoutMs: Infinity,
        onChunk: (stream, chunk) =>
          (stream === 'stdout' ? process.stdout : process.stderr).write(chunk),
      })
      yield* hostSync(() => {
        if (result.error) throw result.error
        if (result.code !== 0) throw new Error('Voice helper staging failed')
      })
      const value = yield* hostNative(() => readFile(resultPath, 'utf8'))
      const parsed = yield* hostSync(() => JSON.parse(value))
      yield* hostNative(() => mkdir(staged, { recursive: true }))
      yield* Effect.gen(function* () {
        const previous = join(scratch, 'previous')
        const exists = yield* hostNative(() =>
          lstat(options.outDir).then(
            () => true,
            (error) => {
              if (error.code === 'ENOENT') return false
              throw error
            }
          )
        )
        if (exists) yield* hostNative(() => move(options.outDir, previous))
        const installed = yield* Effect.exit(hostNative(() => move(staged, options.outDir)))
        if (Exit.isFailure(installed)) {
          if (exists) {
            preserveScratch = true
            yield* hostNative(() => move(previous, options.outDir)).pipe(
              Effect.catch((failure) =>
                Effect.die(
                  new Error(`Could not restore previous Voice output; retained at ${previous}`, {
                    cause: failure.original,
                  })
                )
              )
            )
            preserveScratch = false
          }
          return yield* Effect.failCause(installed.cause)
        }
      }).pipe(Effect.uninterruptible)
      return parsed
    })
  )
  return runHostOperation(program, { signal: options.signal })
}

/** @param {string} path @param {unknown} result */
export function writeVoiceReceipt(path, result) {
  return runHostOperation(
    hostNative(() => writeFile(path, JSON.stringify(result), { flag: 'wx', mode: 0o600 }))
  )
}
