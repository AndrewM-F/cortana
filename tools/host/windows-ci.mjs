import { createHash } from 'node:crypto'
import { constants as fsConstants } from 'node:fs'
import { copyFile, lstat, mkdir, open, writeFile } from 'node:fs/promises'
import { spawn } from 'node:child_process'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { performance } from 'node:perf_hooks'
import { Cause, Effect, Exit } from 'effect'
import {
  HostOperationFailure,
  hostIo,
  hostNative,
  hostResource,
  hostSync,
  runHostOperation,
} from './operation-effect.mjs'
import { ciDelay } from './ci-process.mjs'
import { taskkillEffect } from './windows-taskkill.mjs'

/** @typedef {{name: string, status: 'running' | 'passed' | 'failed', durationMs: number}} WindowsStage */
/** @typedef {{name: string, bytes: number, sha256: string}} WindowsArtifact */
/** @typedef {{schema: number, platform: string, arch: string, ci: boolean, passed: boolean, stages: WindowsStage[], artifacts: WindowsArtifact[], evidence: string, failure?: {stage: string, reason: string}}} WindowsReport */
/** @typedef {{status?: number, exitCode?: number, stdout?: string, stderr?: string, timedOut?: boolean}} CommandResult */
/** @typedef {import('./ci-process.mjs').ClockOptions & {name?: string, command: string, args: readonly string[], cwd: string, env: NodeJS.ProcessEnv, timeout?: number, signal?: AbortSignal, onOutput?: (stream: 'stdout' | 'stderr', chunk: Buffer) => void, spawnProcess?: typeof spawn, spawnSyncProcess?: typeof import('node:child_process').spawnSync}} CommandOptions */
/** @typedef {{child?: import('node:child_process').ChildProcess, closed: boolean, exited: boolean, settled: boolean, stopped: boolean, status: number, timedOut: boolean, stdout: Buffer, stderr: Buffer, failure?: unknown, waiters: Set<() => void>, exits: Set<() => void>, onExit: () => void, onClose: (code: number | null) => void, onError: () => void, onStdout: (chunk: Buffer) => void, onStderr: (chunk: Buffer) => void}} WindowsChild */

const repositoryRoot = resolve(dirname(fileURLToPath(import.meta.url)), '../..')
const MAX_CAPTURE_BYTES = 2 * 1024 * 1024
const MAX_ARTIFACT_BYTES = 2 * 1024 * 1024 * 1024
const MAX_FAILURE_REASON_CHARS = 180

export const WINDOWS_CI_ARTIFACT_NAMES = Object.freeze([
  'win-x64-Cortana-Setup.zip',
  'stable-win-x64-Cortana.tar.zst',
])

/** @type {Readonly<Record<string, number>>} */
const timeoutMs = Object.freeze({
  'javascript-dependencies': 15 * 60_000,
  'python-dependencies': 15 * 60_000,
  'rust-tests': 60 * 60_000,
  'rust-clippy': 45 * 60_000,
  'build-runtime': 45 * 60_000,
  'desktop-core-tests': 45 * 60_000,
  'desktop-core-clippy': 30 * 60_000,
  'javascript-unit': 30 * 60_000,
  'python-unit': 30 * 60_000,
  'release-consistency': 5 * 60_000,
  'desktop-stable-build': 90 * 60_000,
  'desktop-stable-smoke': 10 * 60_000,
})

class WindowsCiStageError extends Error {
  /** @param {string} stage @param {WindowsReport} report @param {string} [reason] */
  constructor(stage, report, reason = 'stage failed') {
    super(`Windows CI stage failed: ${stage}`)
    this.name = 'WindowsCiStageError'
    this.report = report
    this.stage = stage
    this.reason = reason.replace(/[\r\n\t]+/g, ' ').slice(0, MAX_FAILURE_REASON_CHARS)
  }
}

/** @param {Buffer} current @param {Buffer} chunk */
function appendTail(current, chunk) {
  const next = Buffer.concat([current, chunk])
  return next.length > MAX_CAPTURE_BYTES ? next.subarray(next.length - MAX_CAPTURE_BYTES) : next
}

/** @param {unknown} error */
function safeFailureReason(error) {
  const raw = error instanceof Error ? error.message : 'stage failed'
  return raw
    .replace(/(?:[A-Za-z]:)?[/\\](?:[^\s"']+[/\\])*[^\s"']+/g, '<path>')
    .replace(/[\r\n\t]+/g, ' ')
    .slice(0, MAX_FAILURE_REASON_CHARS)
}

/** @param {WindowsChild} state @param {boolean} [exitOnly] @returns {Effect.Effect<void>} */
function waitForCommand(state, exitOnly = false) {
  return Effect.callback((resume) => {
    const child = state.child
    if (
      exitOnly
        ? state.exited ||
          state.closed ||
          !child?.pid ||
          child.exitCode != null ||
          child.signalCode != null
        : state.settled
    ) {
      resume(Effect.void)
      return
    }
    const listeners = exitOnly ? state.exits : state.waiters
    const complete = () => resume(Effect.void)
    listeners.add(complete)
    return Effect.sync(() => {
      listeners.delete(complete)
    })
  })
}

/** @param {WindowsChild} state @param {CommandOptions} options */
function terminateCommand(state, options) {
  return Effect.uninterruptible(
    Effect.gen(function* () {
      const child = state.child
      if (!child || state.closed) return
      if (!state.stopped) {
        state.stopped = true
        yield* Effect.gen(function* () {
          if (child.pid) {
            const pid = child.pid
            const killed = options.spawnSyncProcess
              ? yield* hostSync(() => {
                  const result = options.spawnSyncProcess?.(
                    'taskkill.exe',
                    ['/PID', String(pid), '/T', '/F'],
                    { stdio: 'ignore', timeout: 10_000, windowsHide: true }
                  )
                  return !result?.error && result?.status === 0
                })
              : yield* taskkillEffect(pid, 10_000)
            if (!killed) child.kill('SIGKILL')
          }
        }).pipe(
          Effect.ensuring(
            Effect.sync(() => {
              // An exited launcher can leave a descendant holding inherited pipes.
              child.stdout?.destroy()
              child.stderr?.destroy()
            })
          )
        )
      }
      // Reap the process itself; inherited handles cannot hold this wait open.
      yield* waitForCommand(state, true)
    })
  )
}

/** Run one owned native command with a scoped deadline and bounded captured output. @param {CommandOptions} options */
function runWindowsCommandEffect(options) {
  return Effect.scoped(
    Effect.gen(function* () {
      const state = yield* Effect.acquireRelease(
        Effect.sync(() => {
          const onOutput = options.onOutput ?? ((stream, chunk) => process[stream].write(chunk))
          /** @type {WindowsChild} */
          const owner = {
            closed: false,
            exited: false,
            settled: false,
            stopped: false,
            status: 127,
            timedOut: false,
            stdout: Buffer.alloc(0),
            stderr: Buffer.alloc(0),
            waiters: new Set(),
            exits: new Set(),
            onExit: () => {
              owner.exited = true
              for (const notify of owner.exits) notify()
            },
            onClose: (code) => {
              owner.closed = true
              owner.exited = true
              owner.settled = true
              owner.status = code ?? 1
              for (const notify of owner.waiters) notify()
              for (const notify of owner.exits) notify()
            },
            onError: () => {
              owner.settled = true
              owner.status = 127
              for (const notify of owner.waiters) notify()
            },
            onStdout: (chunk) => capture('stdout', chunk),
            onStderr: (chunk) => capture('stderr', chunk),
          }
          /** @param {'stdout' | 'stderr'} stream @param {Buffer} chunk */
          function capture(stream, chunk) {
            try {
              owner[stream] = appendTail(owner[stream], chunk)
              onOutput(stream, chunk)
            } catch (error) {
              owner.failure = error
              owner.settled = true
              for (const notify of owner.waiters) notify()
            }
          }
          return owner
        }),
        (owner) =>
          terminateCommand(owner, options).pipe(
            Effect.orDie,
            Effect.ensuring(
              Effect.sync(() => {
                owner.child?.off('close', owner.onClose)
                owner.child?.off('exit', owner.onExit)
                owner.child?.off('error', owner.onError)
                owner.child?.stdout?.off('data', owner.onStdout)
                owner.child?.stderr?.off('data', owner.onStderr)
                owner.waiters.clear()
                owner.exits.clear()
              })
            )
          )
      )
      const launched = yield* hostSync(() => {
        const child = (options.spawnProcess ?? spawn)(options.command, [...options.args], {
          cwd: options.cwd,
          env: options.env,
          windowsHide: true,
          stdio: ['ignore', 'pipe', 'pipe'],
        })
        state.child = child
        child.once('exit', state.onExit)
        child.once('close', state.onClose)
        child.once('error', state.onError)
        child.stdout?.on('data', state.onStdout)
        child.stderr?.on('data', state.onStderr)
        return true
      }).pipe(Effect.orElseSucceed(() => false))
      if (!launched) return { status: 127, stdout: '', stderr: '', timedOut: false }
      yield* Effect.raceFirst(
        waitForCommand(state),
        Effect.gen(function* () {
          yield* ciDelay(options.timeout ?? 60_000, options)
          if (state.settled) return
          state.timedOut = true
          yield* terminateCommand(state, options)
        })
      )
      if (state.failure !== undefined)
        return yield* Effect.fail(new HostOperationFailure(state.failure))
      return {
        status: state.timedOut ? 124 : state.status,
        stdout: state.stdout.toString('utf8'),
        stderr: state.stderr.toString('utf8'),
        timedOut: state.timedOut,
      }
    })
  )
}
/** @param {CommandOptions} options */
export const runWindowsCommand = (options) =>
  runHostOperation(runWindowsCommandEffect(options), { signal: options.signal })

/** @param {string} stdout @param {string} root */
function cargoRuntimePath(stdout, root) {
  let executable
  for (const line of stdout.split(/\r?\n/)) {
    if (!line.startsWith('{')) continue
    let message
    try {
      message = JSON.parse(line)
    } catch {
      continue
    }
    if (
      message.reason === 'compiler-artifact' &&
      message.target?.name === 'cortana' &&
      message.target.kind?.includes('bin') &&
      typeof message.executable === 'string'
    ) {
      executable = message.executable
    }
  }
  if (!executable || !/\.exe$/i.test(executable)) {
    throw new Error('Cargo did not report the Windows cortana.exe runtime artifact.')
  }
  return resolve(root, executable)
}

/** @param {string} path */
function assertRuntimeFile(path) {
  return Effect.gen(function* () {
    const metadata = yield* hostIo(() => lstat(path))
    yield* hostSync(() => {
      if (!metadata.isFile() || metadata.isSymbolicLink() || metadata.size === 0)
        throw new Error('The built cortana.exe runtime is not a non-empty regular file.')
    })
  })
}
/** @param {string} root */
function assertFreshPackageOutputs(root) {
  const artifactDirectory = join(root, 'apps', 'desktop-electrobun', 'artifacts')
  const evidenceDirectory = join(root, 'artifacts', 'windows-ci')
  const expected = [
    ...WINDOWS_CI_ARTIFACT_NAMES.map((name) => join(artifactDirectory, name)),
    ...WINDOWS_CI_ARTIFACT_NAMES.map((name) => join(evidenceDirectory, name)),
    join(evidenceDirectory, 'windows-ci-evidence.json'),
  ]
  return Effect.forEach(
    expected,
    (path) =>
      Effect.gen(function* () {
        const metadata = yield* hostIo(() => lstat(path)).pipe(
          Effect.catch((failure) => {
            const error = failure.original
            if (
              typeof error === 'object' &&
              error !== null &&
              'code' in error &&
              error.code === 'ENOENT'
            )
              return Effect.succeed(undefined)
            return Effect.fail(
              new HostOperationFailure(
                new Error('Could not validate the Windows package output directory.', {
                  cause: error,
                })
              )
            )
          })
        )
        if (metadata)
          return yield* Effect.fail(
            new HostOperationFailure(
              new Error('Refusing stale Windows package artifacts; use a clean CI checkout.')
            )
          )
      }),
    { discard: true }
  )
}
/** @param {string} root */
function hashPackageArtifacts(root) {
  const directory = join(root, 'artifacts', 'windows-ci')
  return Effect.forEach(WINDOWS_CI_ARTIFACT_NAMES, (name) =>
    Effect.gen(function* () {
      const path = join(directory, name)
      const metadata = yield* hostIo(() => lstat(path)).pipe(Effect.orElseSucceed(() => null))
      if (!metadata || !metadata.isFile() || metadata.isSymbolicLink() || metadata.size < 1)
        return yield* Effect.fail(
          new HostOperationFailure(
            new Error('The stable Windows package is missing a regular output artifact.')
          )
        )
      if (metadata.size > MAX_ARTIFACT_BYTES)
        return yield* Effect.fail(
          new HostOperationFailure(
            new Error('A stable Windows package artifact exceeded the hash size limit.')
          )
        )
      const sha256 = yield* hostResource(
        hostNative(() => open(path, 'r')),
        (file) =>
          Effect.gen(function* () {
            const hash = createHash('sha256')
            const buffer = Buffer.alloc(64 * 1024)
            let bytes = 0
            while (true) {
              const { bytesRead } = yield* hostNative(() =>
                file.read(buffer, 0, buffer.length, null)
              )
              if (bytesRead === 0) break
              bytes += bytesRead
              if (bytes > MAX_ARTIFACT_BYTES || bytes > metadata.size)
                return yield* Effect.fail(
                  new HostOperationFailure(
                    new Error('A stable Windows package artifact changed during hashing.')
                  )
                )
              hash.update(buffer.subarray(0, bytesRead))
            }
            if (bytes !== metadata.size)
              return yield* Effect.fail(
                new HostOperationFailure(
                  new Error('A stable Windows package artifact changed during hashing.')
                )
              )
            return hash.digest('hex')
          }),
        (file) => Effect.promise(() => file.close())
      )
      return { name, bytes: metadata.size, sha256 }
    })
  )
}
/** @param {string} root */
function copyPackageArtifacts(root) {
  return Effect.gen(function* () {
    const sourceDirectory = join(root, 'apps', 'desktop-electrobun', 'artifacts')
    const destinationDirectory = join(root, 'artifacts', 'windows-ci')
    yield* hostNative(() => mkdir(destinationDirectory, { recursive: true }))
    yield* Effect.forEach(
      WINDOWS_CI_ARTIFACT_NAMES,
      (name) =>
        hostNative(() =>
          copyFile(
            join(sourceDirectory, name),
            join(destinationDirectory, name),
            fsConstants.COPYFILE_EXCL
          )
        ),
      { discard: true }
    )
  })
}
/** @param {string} name @param {string} command @param {string[]} args @param {NodeJS.ProcessEnv} [environment] @param {number} [timeout] */
function commandStage(name, command, args, environment = {}, timeout = timeoutMs[name]) {
  return { name, command, args, environment, timeout }
}
/** @param {string} root @param {WindowsReport} report */
function writeEvidence(root, report) {
  return Effect.gen(function* () {
    const path = join(root, 'artifacts', 'windows-ci', 'windows-ci-evidence.json')
    yield* hostNative(() => mkdir(dirname(path), { recursive: true }))
    yield* hostNative(() => writeFile(path, `${JSON.stringify(report, null, 2)}\n`, { flag: 'wx' }))
    return relative(root, path).replaceAll('\\', '/')
  })
}

/** @typedef {{root?: string, platform?: string, arch?: string, env?: NodeJS.ProcessEnv, signal?: AbortSignal, runCommand?: (options: CommandOptions) => Promise<CommandResult>, now?: () => number, onProgress?: (message: string) => void}} WindowsOptions */
/** Run the native-only Windows x64 sequence. External commands can be supplied by synthetic tests. @param {WindowsOptions} [options] */
function runWindowsCiEffect({
  root = repositoryRoot,
  platform = process.platform,
  arch = process.arch,
  env = process.env,
  runCommand,
  now = () => performance.now(),
  onProgress = (message) => console.log(message),
} = {}) {
  return Effect.gen(function* () {
    if (platform !== 'win32' || arch !== 'x64' || env.CI !== 'true')
      return yield* Effect.fail(
        new HostOperationFailure(new Error('Windows x64 CI only: require win32, x64, and CI=true.'))
      )
    const projectRoot = resolve(root)
    /** @type {WindowsReport} */
    const report = {
      schema: 1,
      platform,
      arch,
      ci: true,
      passed: false,
      stages: [],
      artifacts: [],
      evidence: 'artifacts/windows-ci/windows-ci-evidence.json',
    }
    /** @template A @param {string} name @param {() => Effect.Effect<A, HostOperationFailure>} action */
    const runStage = (name, action) =>
      Effect.gen(function* () {
        const started = now()
        /** @type {WindowsStage} */
        const stage = { name, status: 'running', durationMs: 0 }
        report.stages.push(stage)
        yield* hostSync(() => onProgress(`[windows-ci] starting ${name}`))
        return yield* Effect.suspend(action).pipe(
          Effect.onExit((exit) =>
            Effect.sync(() => {
              stage.status = Exit.isSuccess(exit) ? 'passed' : 'failed'
              stage.durationMs = Math.max(0, Math.round(now() - started))
              if (Exit.isFailure(exit) && Cause.hasInterrupts(exit.cause))
                report.failure = { stage: name, reason: 'stage interrupted' }
              onProgress(
                `[windows-ci] ${stage.status} ${name} (${(stage.durationMs / 1000).toFixed(2)}s)`
              )
            })
          ),
          Effect.mapError(
            (error) =>
              new HostOperationFailure(
                new WindowsCiStageError(name, report, safeFailureReason(error.original))
              )
          )
        )
      })
    /** @param {ReturnType<typeof commandStage>} stage @param {NodeJS.ProcessEnv} [stageEnv] */
    const execute = (stage, stageEnv = env) =>
      Effect.gen(function* () {
        const request = {
          name: stage.name,
          command: stage.command,
          args: stage.args,
          cwd: projectRoot,
          env: stageEnv,
          timeout: stage.timeout,
        }
        /** @type {CommandResult} */
        const result = yield* runCommand
          ? hostNative((signal) => runCommand({ ...request, signal }))
          : runWindowsCommandEffect(request)
        if ((result.exitCode ?? result.status) !== 0)
          return yield* Effect.fail(
            new HostOperationFailure(
              new Error(result.timedOut ? 'command timed out' : 'command returned nonzero')
            )
          )
        return result
      })
    const workflow = Effect.gen(function* () {
      yield* runStage('fresh-output-check', () => assertFreshPackageOutputs(projectRoot))
      yield* runStage('javascript-dependencies', () =>
        execute(commandStage('javascript-dependencies', 'bun', ['install', '--frozen-lockfile']))
      )
      yield* runStage('python-dependencies', () =>
        execute(commandStage('python-dependencies', 'uv', ['sync', '--locked']))
      )
      yield* runStage('rust-tests', () =>
        execute(
          commandStage('rust-tests', 'cargo', ['test', '--locked', '--workspace', '--all-targets'])
        )
      )
      yield* runStage('rust-clippy', () =>
        execute(
          commandStage('rust-clippy', 'cargo', [
            'clippy',
            '--locked',
            '--workspace',
            '--all-targets',
            '--',
            '-D',
            'warnings',
          ])
        )
      )

      const runtimeBuild = yield* runStage('build-runtime', () =>
        execute(
          commandStage('build-runtime', 'cargo', [
            'build',
            '--locked',
            '--bin',
            'cortana',
            '--release',
            '--message-format=json-render-diagnostics',
          ])
        )
      )
      const runtime = yield* runStage('runtime-artifact', () =>
        hostSync(() => cargoRuntimePath(runtimeBuild.stdout ?? '', projectRoot))
      )
      yield* runStage('verify-runtime', () => assertRuntimeFile(runtime))
      const desktopEnv = { ...env, CORTANA_TEST_RUNTIME: runtime }

      yield* runStage('desktop-core-tests', () =>
        execute(
          commandStage('desktop-core-tests', 'cargo', [
            'test',
            '--locked',
            '--manifest-path',
            'apps/desktop/core/Cargo.toml',
            '--all-targets',
          ]),
          desktopEnv
        )
      )
      yield* runStage('desktop-core-clippy', () =>
        execute(
          commandStage('desktop-core-clippy', 'cargo', [
            'clippy',
            '--locked',
            '--manifest-path',
            'apps/desktop/core/Cargo.toml',
            '--all-targets',
            '--',
            '-D',
            'warnings',
          ]),
          desktopEnv
        )
      )

      yield* runStage('javascript-unit', () =>
        execute(commandStage('javascript-unit', 'bun', ['scripts/ci/run-js-tests.mjs']))
      )
      yield* runStage('python-unit', () =>
        execute(
          commandStage('python-unit', 'uv', [
            'run',
            '--locked',
            'pytest',
            '-m',
            'not integration and not smoke',
          ])
        )
      )
      yield* runStage('release-consistency', () =>
        execute(
          commandStage('release-consistency', 'uv', [
            'run',
            '--locked',
            'python',
            'scripts/release/check-release-consistency.py',
          ])
        )
      )

      yield* runStage('desktop-stable-build', () =>
        execute(
          commandStage('desktop-stable-build', 'bun', [
            'run',
            '--cwd',
            'apps/desktop-electrobun',
            'build:release',
          ])
        )
      )
      yield* runStage('desktop-stable-smoke', () =>
        execute(
          commandStage('desktop-stable-smoke', 'bun', [
            'apps/desktop-electrobun/scripts/smoke.ts',
            '--environment=stable',
          ])
        )
      )
      yield* runStage('artifact-copy', () => copyPackageArtifacts(projectRoot))
      yield* runStage('artifact-hashes', () =>
        hashPackageArtifacts(projectRoot).pipe(
          Effect.tap((artifacts) =>
            Effect.sync(() => {
              report.artifacts = artifacts
            })
          )
        )
      )

      return report
    }).pipe(
      Effect.scoped,
      Effect.mapError((error) => {
        const failure =
          error.original instanceof WindowsCiStageError
            ? error.original
            : new WindowsCiStageError('evidence-write', report, 'could not write evidence JSON')
        report.failure = { stage: failure.stage, reason: failure.reason }
        return new HostOperationFailure(failure)
      })
    )
    // The stage scopes finish before evidence is committed; interruption records a
    // failed sequence and cannot advance to the next command or artifact stage.
    return yield* workflow.pipe(
      Effect.onExit((exit) =>
        Effect.gen(function* () {
          report.passed = Exit.isSuccess(exit)
          if (Exit.isFailure(exit) && !report.failure)
            report.failure = { stage: 'interrupted', reason: 'stage interrupted' }
          const written = yield* Effect.exit(writeEvidence(projectRoot, report))
          if (Exit.isFailure(written) && Exit.isSuccess(exit)) {
            report.passed = false
            const failure = new WindowsCiStageError(
              'evidence-write',
              report,
              'could not write evidence JSON'
            )
            report.failure = { stage: failure.stage, reason: failure.reason }
            yield* hostSync(() => onProgress(`[windows-ci] result: ${JSON.stringify(report)}`))
            return yield* Effect.fail(new HostOperationFailure(failure))
          }
          if (Exit.isSuccess(written)) report.evidence = written.value
          yield* hostSync(() => {
            if (report.passed) onProgress(`[windows-ci] evidence: ${report.evidence}`)
            onProgress(`[windows-ci] result: ${JSON.stringify(report)}`)
          })
        })
      )
    )
  })
}
/** @param {WindowsOptions} [options] */
export const runWindowsCi = (options = {}) =>
  runHostOperation(runWindowsCiEffect(options), { signal: options.signal })
