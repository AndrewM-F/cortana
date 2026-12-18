import { spawn } from 'node:child_process'
import { mkdir, mkdtemp, readFile, realpath, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { Effect } from 'effect'
import { hostNative, hostSync, runHostCli, runHostOperation } from './operation-effect.ts'
import { macDefaultKeychainEffect, prepareMacSmokeKeychainEffect } from './mac-smoke-keychain.ts'
import { hostedMacInstallerHandoffEffect } from './mac-installer-handoff.ts'
import { stopSmokeTreeEffect } from './smoke-process-cleanup.ts'
import type { ChildProcess } from 'node:child_process'

type SmokeOptions = {
  launcher: string
  timeoutMs: number
  reportToFile: boolean
  expectedVersion?: string
  hostedMacBundle?: string
  signal?: AbortSignal
  platform?: NodeJS.Platform
  smokeEnv: string
  resultFileEnv: string
  resultPrefix: string
  rendererPrefix: string
  verdict: (output: string) => string | undefined
}
type Owner = {
  child: ChildProcess
  output: string
  closed: boolean
  exit?: { code: number | null; signal: NodeJS.Signals | null }
  waiters: Set<() => void>
}

function waitFor(owner: Owner, closeOnly: boolean) {
  return Effect.callback((resume) => {
    if (closeOnly ? owner.closed : owner.exit !== undefined) return resume(Effect.void)
    const done = () => {
      if (closeOnly ? owner.closed : owner.exit !== undefined) resume(Effect.void)
    }
    owner.waiters.add(done)
    return Effect.sync(() => {
      owner.waiters.delete(done)
    })
  })
}

function optionalText(path: string) {
  return hostNative(() => readFile(path, 'utf8')).pipe(
    Effect.catch((failure) =>
      (failure.original as NodeJS.ErrnoException)?.code === 'ENOENT'
        ? Effect.succeed(undefined)
        : Effect.fail(failure)
    )
  )
}

function smokeEffect(options: SmokeOptions) {
  const platform = options.platform ?? process.platform
  return Effect.gen(function* () {
    const temporaryRoot =
      platform === 'darwin' ? yield* hostNative(() => realpath(tmpdir())) : tmpdir()
    const outcome = yield* Effect.scoped(
      Effect.gen(function* () {
        const home = yield* Effect.acquireRelease(
          hostNative(() => mkdtemp(join(temporaryRoot, 'cortana-electrobun-smoke-'))),
          (path) =>
            Effect.promise(() =>
              rm(path, { recursive: true, force: true, maxRetries: 20, retryDelay: 500 })
            )
        )
        if (platform === 'darwin') yield* prepareMacSmokeKeychainEffect(home)
        const resultFile = options.reportToFile ? join(home, 'desktop-smoke-result.txt') : undefined
        for (const directory of ['local', 'roaming', 'data', 'config', 'cache'])
          yield* hostNative(() => mkdir(join(home, directory), { recursive: true }))
        const handoff = options.hostedMacBundle
          ? yield* hostedMacInstallerHandoffEffect(home, options.hostedMacBundle)
          : undefined
        const env = {
          ...process.env,
          ...handoff?.env,
          [options.smokeEnv]: '1',
          [options.resultFileEnv]: resultFile,
          HOME: home,
          USERPROFILE: home,
          LOCALAPPDATA: join(home, 'local'),
          APPDATA: join(home, 'roaming'),
          XDG_DATA_HOME: join(home, 'data'),
          XDG_CONFIG_HOME: join(home, 'config'),
          XDG_CACHE_HOME: join(home, 'cache'),
          CORTANA_CONFIG: join(home, 'config', 'cortana', 'config.toml'),
        }
        if (platform === 'darwin') {
          const runner = yield* macDefaultKeychainEffect(process.env)
          const scratch = yield* macDefaultKeychainEffect(env)
          yield* Effect.sync(() =>
            console.log(`macOS smoke default user keychain: runner=${runner} scratch=${scratch}`)
          )
        }
        yield* Effect.sync(() =>
          console.log(`Launching ${options.launcher} (timeout ${options.timeoutMs} ms)`)
        )
        const owner = yield* Effect.acquireRelease(
          hostSync(() => {
            const child = spawn(options.launcher, [], {
              cwd: dirname(options.launcher),
              detached: platform !== 'win32',
              windowsHide: false,
              stdio: ['ignore', 'pipe', 'pipe'],
              env,
            })
            const state: Owner = {
              child,
              output: '',
              closed: false,
              waiters: new Set(),
            }
            const capture = (chunk: Buffer, sink: NodeJS.WriteStream) => {
              const text = chunk.toString('utf8')
              if (state.output.length < 4 * 1024 * 1024) state.output += text
              sink.write(text)
            }
            child.stdout?.on('data', (chunk) => capture(chunk, process.stdout))
            child.stderr?.on('data', (chunk) => capture(chunk, process.stderr))
            const notify = () => {
              for (const waiter of state.waiters) waiter()
            }
            child.on(handoff ? 'close' : 'exit', (code, signal) => {
              state.exit = { code, signal }
              notify()
            })
            child.on('error', (error) => {
              state.output += `\nspawn failed: ${String(error)}`
              state.exit = { code: null, signal: null }
              notify()
            })
            child.on('close', () => {
              state.closed = true
              notify()
            })
            return state
          }),
          (state) =>
            Effect.gen(function* () {
              if (state.child.pid) yield* stopSmokeTreeEffect(state.child.pid, home, { platform })
              yield* waitFor(state, true)
            })
        )
        const timedOut = yield* Effect.raceFirst(
          waitFor(owner, false).pipe(Effect.as(false)),
          Effect.sleep(options.timeoutMs).pipe(Effect.as(true))
        )
        if (timedOut && owner.child.pid)
          yield* stopSmokeTreeEffect(owner.child.pid, home, { platform })
        const installedExit = handoff ? yield* optionalText(handoff.exitFile) : undefined
        if (resultFile) {
          const report = yield* optionalText(resultFile)
          if (report !== undefined) {
            owner.output += `\n${report}`
            yield* Effect.sync(() => process.stdout.write(report))
          }
        }
        return {
          output: owner.output,
          result: owner.exit ?? { code: null, signal: null },
          installedExit: installedExit?.trim(),
          timedOut,
          handoff: Boolean(handoff),
        }
      })
    )
    yield* hostSync(() => {
      const verdict = options.verdict(outcome.output)
      if (outcome.timedOut)
        throw new Error(`Smoke test timed out after ${options.timeoutMs} ms (verdict: ${verdict})`)
      if (outcome.handoff && outcome.installedExit !== '0')
        throw new Error('The macOS installer did not complete the exact installed-app handoff')
      if (verdict !== 'pass')
        throw new Error(
          `The app did not report a passing smoke result (verdict: ${verdict}, exit ${outcome.result.code ?? outcome.result.signal})`
        )
      if (outcome.result.code !== 0)
        throw new Error(
          `The app reported a pass but exited with ${outcome.result.code ?? outcome.result.signal}`
        )
      if (options.expectedVersion !== undefined) {
        const lines = outcome.output.split(/\r?\n/)
        const receipt = lines.find((line) => line.startsWith(options.resultPrefix + 'pass '))
        const actual = receipt && JSON.parse(receipt.slice((options.resultPrefix + 'pass ').length))
        if (
          actual?.desktop_version !== options.expectedVersion ||
          !lines.includes(options.rendererPrefix + 'loaded')
        )
          throw new Error(
            'Installed release did not load its renderer and report the exact version'
          )
      }
      console.log('Electrobun launch smoke passed: the bridge answered desktop_info')
    })
  })
}

export function runDesktopSmoke(options: SmokeOptions) {
  return runHostOperation(smokeEffect(options), { signal: options.signal })
}

export function runDesktopSmokeCli(operation: (signal: AbortSignal) => Promise<void>) {
  return runHostCli(operation)
}
