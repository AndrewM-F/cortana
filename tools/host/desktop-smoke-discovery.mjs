import { readHostBytes } from './operation-effect.mjs'
import { mkdtemp, readdir, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.mjs'
import { hostNative, hostSync, runHostOperation } from './operation-effect.mjs'

/** @typedef {{packageRoot: string, buildDirectory: string, environment: 'dev' | 'stable', timeoutMs: number, platform?: NodeJS.Platform, env?: NodeJS.ProcessEnv, signal?: AbortSignal, findLauncher: (paths: string[]) => string, run: (launcher: string, timeoutMs: number, reportToFile: boolean, signal: AbortSignal) => Promise<void>, runProcess?: typeof runCiProcessEffect}} DiscoveryOptions */

/** @param {string} directory @returns {Effect.Effect<string[], import('./operation-effect.mjs').HostOperationFailure>} */
function listFilesEffect(directory) {
  return Effect.gen(function* () {
    /** @type {string[]} */ const found = []
    const entries = yield* hostNative(() => readdir(directory, { withFileTypes: true }))
    for (const entry of entries) {
      const path = join(directory, entry.name)
      if (entry.isDirectory()) found.push(...(yield* listFilesEffect(path)))
      else found.push(path)
    }
    return found
  })
}

/** @param {DiscoveryOptions} options */
function discoverEffect(options) {
  const platform = options.platform ?? process.platform
  const env = options.env ?? process.env
  return Effect.scoped(
    Effect.gen(function* () {
      const mac = platform === 'darwin'
      const windows = platform === 'win32'
      const packagePayload =
        (mac || windows) && options.environment === 'stable'
          ? yield* Effect.acquireRelease(
              hostNative(() => mkdtemp(join(tmpdir(), 'cortana-stable-payload-'))),
              (path) =>
                Effect.promise(() => rm(path, { recursive: true, force: true, maxRetries: 20 }))
            )
          : undefined
      const buildRoot = packagePayload ?? join(options.packageRoot, 'build', options.buildDirectory)
      if (packagePayload) {
        const filename = mac
          ? `${options.buildDirectory}-Cortana.app.tar.zst`
          : `${options.buildDirectory}-Cortana.tar.zst`
        const archive = join(options.packageRoot, 'artifacts', filename)
        let tarInput = archive
        if (mac) {
          tarInput = join(packagePayload, 'Cortana.tar')
          const compressed = yield* hostNative((signal) => readHostBytes(archive, signal))
          const tar = yield* hostSync(() => Bun.zstdDecompressSync(compressed))
          yield* hostNative(() => writeFile(tarInput, tar))
        }
        const systemTar = mac
          ? '/usr/bin/tar'
          : join(env.SystemRoot ?? 'C:\\Windows', 'System32', 'tar.exe')
        let stderr = ''
        let stdoutBytes = 0
        let stderrBytes = 0
        const extraction = yield* (options.runProcess ?? runCiProcessEffect)({
          command: systemTar,
          args: ['-xf', tarInput, '-C', packagePayload],
          timeoutMs: 120_000,
          onChunk: (stream, chunk) => {
            if (stream === 'stdout') stdoutBytes += chunk.length
            else {
              stderrBytes += chunk.length
              stderr += chunk.toString('utf8')
            }
            if (stdoutBytes > 1024 * 1024 || stderrBytes > 1024 * 1024)
              throw new Error('tar output exceeded limit')
          },
        })
        if (extraction.code !== 0 || extraction.error || extraction.timedOut)
          return yield* hostSync(() => {
            throw new Error(`Could not extract ${archive}: ${extraction.error ?? stderr}`)
          })
      }
      const paths = yield* listFilesEffect(buildRoot).pipe(
        Effect.catch(() =>
          hostSync(() => {
            throw new Error(
              `Missing ${buildRoot}; build the ${options.environment} desktop payload first`
            )
          })
        )
      )
      const launcher = yield* hostSync(() => options.findLauncher(paths))
      yield* hostNative((signal) =>
        options.run(launcher, options.timeoutMs, windows && packagePayload !== undefined, signal)
      )
    })
  )
}

/** @param {DiscoveryOptions} options */
export function runSmokeDiscovery(options) {
  return runHostOperation(discoverEffect(options), { signal: options.signal })
}
