import { createHash } from 'node:crypto'
import { createReadStream } from 'node:fs'
import { copyFile, lstat, mkdir, mkdtemp, realpath, rename, rm, writeFile } from 'node:fs/promises'
import { spawn } from 'node:child_process'
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from 'node:path'
import { fileURLToPath } from 'node:url'
import { Effect } from 'effect'
import { hostIo, hostResource, hostSync, runHostOperation } from './operation-effect.mjs'

const RESTORE_SCRIPT = fileURLToPath(
  new URL('../../scripts/desktop/restore-windows-source.ps1', import.meta.url)
)
const MAX_BUNDLE_BYTES = 512 * 1024 * 1024
const MAX_RESTORE_SCRIPT_BYTES = 128 * 1024
const MAX_RECEIPT_BYTES = 4096
const COMMAND_TIMEOUT_MS = 10 * 60_000
const MAX_COMMAND_OUTPUT_BYTES = 64 * 1024
const RECEIPT_CONTRACT = 'cortana.ci-source.v1'

/** @param {Buffer} current @param {Buffer} chunk */
function appendTail(current, chunk) {
  const next = Buffer.concat([current, chunk])
  return next.length > MAX_COMMAND_OUTPUT_BYTES
    ? next.subarray(next.length - MAX_COMMAND_OUTPUT_BYTES)
    : next
}
/** @param {unknown} error */
function errorCode(error) {
  return error !== null && typeof error === 'object' && 'code' in error ? error.code : undefined
}
/** @typedef {{cwd: string, timeoutMs?: number, outputPath?: string, maxOutputBytes?: number, terminateGraceMs?: number, platform?: string, spawnProcess?: typeof spawn, killProcessGroup?: (pid: number, signal: NodeJS.Signals) => unknown}} GitOptions */
/** @typedef {{status: number, stdout: string}} GitResult */

/** @param {string} command @param {string[]} args @param {GitOptions} options */
function runGitEffect(command, args, options) {
  return Effect.gen(function* () {
    const {
      cwd,
      timeoutMs = COMMAND_TIMEOUT_MS,
      outputPath,
      maxOutputBytes,
      terminateGraceMs = 1000,
      platform = process.platform,
      spawnProcess = spawn,
      killProcessGroup = process.kill,
    } = options
    const owner = yield* Effect.acquireRelease(
      hostSync(() => {
        let child
        try {
          child = spawnProcess(command, args, {
            cwd,
            shell: false,
            windowsHide: true,
            detached: platform === 'linux',
            stdio: ['ignore', 'pipe', 'pipe'],
          })
        } catch {
          throw new Error('Could not start Git for Windows source export.')
        }
        const state = {
          child,
          closed: false,
          failedStart: false,
          onClose: () => {
            state.closed = true
          },
          onError: () => {
            state.failedStart = true
          },
        }
        child.once('close', state.onClose)
        child.once('error', state.onError)
        return state
      }),
      (owned) =>
        Effect.gen(function* () {
          const { child } = owned
          if (!owned.closed && !owned.failedStart) {
            let groupSignaled = false
            if (platform === 'linux' && child.pid) {
              try {
                killProcessGroup(-child.pid, 'SIGKILL')
                groupSignaled = true
              } catch {
                /* Fall back to the direct child. */
              }
            }
            if (!groupSignaled) {
              try {
                child.kill('SIGKILL')
              } catch {
                /* Pipes are still bounded below. */
              }
            }
            const closed = Effect.callback((resume) => {
              if (owned.closed) {
                resume(Effect.succeed(true))
                return
              }
              const close = () => resume(Effect.succeed(true))
              child.once('close', close)
              return Effect.sync(() => child.off('close', close))
            })
            const settled = yield* Effect.raceFirst(
              closed,
              Effect.sleep(terminateGraceMs).pipe(Effect.as(false))
            )
            if (!settled) {
              child.stdout?.destroy()
              child.stderr?.destroy()
            }
          }
          child.off('close', owned.onClose)
          child.off('error', owned.onError)
        })
    )
    const completed = /** @type {Effect.Effect<GitResult>} */ (
      Effect.callback((resume) => {
        let stdout = Buffer.alloc(0),
          stderr = Buffer.alloc(0)
        const child = owner.child
        /** @param {Buffer} chunk */
        const out = (chunk) => {
          stdout = appendTail(stdout, chunk)
        }
        /** @param {Buffer} chunk */
        const err = (chunk) => {
          stderr = appendTail(stderr, chunk)
        }
        const clear = () => {
          child.stdout?.off('data', out)
          child.stderr?.off('data', err)
          child.off('error', failed)
          child.off('close', close)
        }
        const failed = () => {
          clear()
          resume(Effect.die(new Error('Git source export process failed to start.')))
        }
        /** @param {number | null} code */
        const close = (code) => {
          clear()
          resume(
            code === 0
              ? Effect.succeed({ status: 0, stdout: stdout.toString('utf8') })
              : Effect.die(new Error('Git source export command failed.'))
          )
        }
        child.stdout?.on('data', out)
        child.stderr?.on('data', err)
        child.once('error', failed)
        child.once('close', close)
        return Effect.sync(clear)
      })
    )
    const deadline = Effect.sleep(timeoutMs).pipe(
      Effect.flatMap(() => Effect.die(new Error('Git source export timed out.')))
    )
    const bounded = Effect.raceFirst(completed, deadline)
    if (!outputPath || !maxOutputBytes) return yield* bounded
    const sizeWatch = Effect.forever(
      Effect.gen(function* () {
        yield* Effect.sleep(100)
        const info = yield* hostIo(() => lstat(outputPath)).pipe(
          Effect.catch((failure) =>
            errorCode(failure.original) === 'ENOENT'
              ? Effect.succeed(undefined)
              : Effect.die(new Error('Could not inspect the growing Git bundle.'))
          )
        )
        if (info && info.size > maxOutputBytes)
          throw new Error(`Git bundle exceeded maximum ${maxOutputBytes}-byte size.`)
      })
    )
    return yield* Effect.raceFirst(bounded, sizeWatch)
  }).pipe(Effect.scoped)
}

/** @param {string} command @param {string[]} args @param {GitOptions} options */
export function runGit(command, args, options) {
  return runHostOperation(runGitEffect(command, args, options))
}

/** @param {string} path */
function hashFileEffect(path) {
  return hostResource(
    hostSync(() => createReadStream(path)[Symbol.asyncIterator]()),
    (chunks) =>
      Effect.gen(function* () {
        const hash = createHash('sha256')
        for (;;) {
          const next = yield* hostIo(() => chunks.next())
          if (next.done) break
          hash.update(next.value)
        }
        return hash.digest('hex')
      }),
    (chunks) => Effect.promise(() => Promise.resolve(chunks.return?.())).pipe(Effect.asVoid)
  )
}

/** @param {string} path @param {number} maximumBytes */
function requirePlainFileEffect(path, maximumBytes) {
  return Effect.gen(function* () {
    const info = yield* hostIo(() => lstat(path)).pipe(Effect.catch(() => Effect.succeed(null)))
    if (
      !info ||
      !info.isFile() ||
      info.isSymbolicLink() ||
      info.size < 1 ||
      info.size > maximumBytes
    )
      throw new Error('A Windows source transport file is missing or outside its size limit.')
    return info
  })
}

/** @param {string} path @returns {Effect.Effect<string, import('./operation-effect.mjs').HostOperationFailure>} */
function canonicalDirectoryEffect(path) {
  return Effect.gen(function* () {
    const info = yield* hostIo(() => lstat(path)).pipe(
      Effect.catch((failure) =>
        errorCode(failure.original) === 'ENOENT' ? Effect.succeed(null) : Effect.fail(failure)
      )
    )
    if (info) {
      const canonical = yield* hostIo(() => realpath(path))
      if (!(yield* hostIo(() => lstat(canonical))).isDirectory())
        throw new Error('Windows source output parent must be a directory.')
      return canonical
    }
    const parent = dirname(path)
    if (parent === path) throw new Error('Windows source output parent is unavailable.')
    return join(yield* canonicalDirectoryEffect(parent), basename(path))
  })
}

/** @typedef {{sourceDirectory?: string, outputDirectory?: string, expectedSha?: string, restoreScriptPath?: string, maxBundleBytes?: number, runGit?: typeof runGit}} ExportOptions */
/** @param {ExportOptions} [options] */
function exportWindowsSourceEffect(options = {}) {
  return Effect.gen(function* () {
    const {
      sourceDirectory,
      outputDirectory,
      expectedSha,
      restoreScriptPath = RESTORE_SCRIPT,
      maxBundleBytes = MAX_BUNDLE_BYTES,
      runGit: gitRunner = runGit,
    } = options

    if (!/^[0-9a-f]{40}$/.test(expectedSha ?? '')) {
      throw new Error('Expected source revision must be a lowercase 40-character SHA-1.')
    }
    if (
      !Number.isSafeInteger(maxBundleBytes) ||
      maxBundleBytes < 1 ||
      maxBundleBytes > MAX_BUNDLE_BYTES
    ) {
      throw new Error('Git bundle byte limit must be between 1 byte and 512 MiB.')
    }

    const sourcePath = /** @type {string} */ (sourceDirectory)
    const outputPath = /** @type {string} */ (outputDirectory)
    const sourceInfo = yield* hostIo(() => lstat(sourcePath).catch(() => null))
    if (!sourceInfo?.isDirectory() || sourceInfo.isSymbolicLink()) {
      throw new Error('Source checkout must be a plain directory.')
    }
    const sourceRoot = yield* hostIo(() => realpath(sourcePath))
    const requestedTarget = resolve(outputPath)
    const parent = yield* canonicalDirectoryEffect(dirname(requestedTarget))
    const target = join(parent, basename(requestedTarget))
    const pathFromSource = relative(sourceRoot, target)
    if (
      !isAbsolute(pathFromSource) &&
      pathFromSource !== '..' &&
      !pathFromSource.startsWith(`..${sep}`)
    ) {
      throw new Error('Windows source output must be outside the source checkout.')
    }
    if (
      yield* hostIo(() =>
        lstat(target).then(
          () => true,
          (error) => error.code !== 'ENOENT'
        )
      )
    ) {
      throw new Error('Windows source output directory already exists.')
    }

    const restoreInfo = yield* requirePlainFileEffect(restoreScriptPath, MAX_RESTORE_SCRIPT_BYTES)
    yield* hostIo(() => mkdir(parent, { recursive: true }))
    let published = false
    return yield* hostResource(
      hostIo(() => mkdtemp(join(parent, '.windows-source-export-'))),
      (staging) =>
        Effect.gen(function* () {
          const head = (yield* hostIo(() =>
            gitRunner('git', ['rev-parse', 'HEAD'], { cwd: sourceRoot })
          )).stdout.trim()
          if (!/^[0-9a-f]{40}$/.test(head) || head !== expectedSha) {
            throw new Error('Source HEAD does not match the requested revision.')
          }

          const bundlePath = join(staging, 'source.bundle')
          yield* hostIo(() =>
            gitRunner('git', ['bundle', 'create', bundlePath, 'HEAD'], {
              cwd: sourceRoot,
              outputPath: bundlePath,
              maxOutputBytes: maxBundleBytes,
            })
          )
          const bundleInfo = yield* hostIo(() => lstat(bundlePath).catch(() => null))
          if (!bundleInfo?.isFile() || bundleInfo.isSymbolicLink() || bundleInfo.size < 1) {
            throw new Error('Git bundle is missing or is not a regular file.')
          }
          if (bundleInfo.size > maxBundleBytes) {
            throw new Error(`Git bundle exceeded maximum ${maxBundleBytes}-byte size.`)
          }
          yield* hostIo(() =>
            gitRunner('git', ['bundle', 'verify', bundlePath], { cwd: sourceRoot })
          )
          const restoreCopy = join(staging, 'restore.ps1')
          yield* hostIo(() => copyFile(restoreScriptPath, restoreCopy))
          const receipt = {
            contract: RECEIPT_CONTRACT,
            source_sha: expectedSha,
            archive_sha256: yield* hashFileEffect(bundlePath),
            archive_bytes: bundleInfo.size,
            restore_sha256: yield* hashFileEffect(restoreCopy),
          }
          if (restoreInfo.size !== (yield* hostIo(() => lstat(restoreCopy))).size) {
            throw new Error('Restore helper changed while creating the Windows source export.')
          }
          const receiptBytes = Buffer.from(`${JSON.stringify(receipt, null, 2)}\n`)
          if (receiptBytes.length > MAX_RECEIPT_BYTES)
            throw new Error('Windows source receipt exceeded its size limit.')
          yield* hostIo(() =>
            writeFile(join(staging, 'receipt.json'), receiptBytes, { flag: 'wx' })
          )
          yield* hostIo(() => rename(staging, target))
          published = true
          return receipt
        }),
      (staging) =>
        published
          ? Effect.void
          : Effect.promise(() => rm(staging, { recursive: true, force: true }))
    )
  })
}
/** @param {ExportOptions} [options] */
export function exportWindowsSource(options) {
  return runHostOperation(exportWindowsSourceEffect(options))
}
/** @param {string[]} argv */
export function parseArguments(argv) {
  const options = new Map()
  for (let index = 0; index < argv.length; index += 1) {
    const name = argv[index]
    if (!['--root', '--output', '--expected-sha'].includes(name)) {
      throw new Error(`Unknown Windows source export argument: ${name}`)
    }
    if (options.has(name) || !argv[index + 1] || argv[index + 1].startsWith('--')) {
      throw new Error(`Missing or duplicate value for ${name}.`)
    }
    options.set(name, argv[++index])
  }
  const sourceDirectory = options.get('--root')
  const outputDirectory = options.get('--output')
  const expectedSha = options.get('--expected-sha')
  if (!sourceDirectory || !outputDirectory || !expectedSha) {
    throw new Error('Required: --root, --output, and --expected-sha.')
  }
  return { sourceDirectory, outputDirectory, expectedSha }
}
