import { spawn, spawnSync } from 'node:child_process'
import { Effect } from 'effect'
import { hostSync } from './operation-effect.ts'
import { groupHasLiveMembersEffect } from './process-group.ts'
import { taskkillEffect } from './windows-taskkill.ts'
import type { ChildProcess } from 'node:child_process'

export function signalTree(child: ChildProcess, signal: NodeJS.Signals) {
  if (process.platform === 'win32') {
    if (child.pid)
      spawnSync('taskkill', ['/PID', String(child.pid), '/T', '/F'], {
        stdio: 'ignore',
        windowsHide: true,
        timeout: 5_000,
      })
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL')
    return
  }
  try {
    if (child.pid) process.kill(-child.pid, signal)
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'ESRCH') child.kill(signal)
  }
}

export type ClockOptions = {
  setTimeoutFn?: typeof setTimeout
  clearTimeoutFn?: typeof clearTimeout
}
export function ciDelay(milliseconds: number, options: ClockOptions = {}): Effect.Effect<void> {
  if (!options.setTimeoutFn) return Effect.sleep(milliseconds)
  const setTimer = options.setTimeoutFn
  const clearTimer = options.clearTimeoutFn ?? clearTimeout
  return Effect.callback((resume) => {
    let fired = false
    const timer = setTimer(() => {
      fired = true
      resume(Effect.void)
    }, milliseconds)
    return Effect.sync(() => {
      if (!fired) clearTimer(timer)
    })
  })
}

export type CiProcessOptions = ClockOptions & {
  command: string
  args: readonly string[]
  cwd?: string | URL
  env?: NodeJS.ProcessEnv
  inheritStdio?: boolean
  timeoutMs: number
  gracePeriodMs?: number
  spawnProcess?: typeof spawn
  signalTreeFn?: typeof signalTree
  onChild?: (child: ChildProcess) => void
  onChunk?: (stream: 'stdout' | 'stderr', chunk: Buffer) => void
  onTimeout?: (child: ChildProcess) => void
  onTimeoutEffect?: (child: ChildProcess) => Effect.Effect<void>
}
type ChildOwner = {
  child?: ChildProcess
  closed: boolean
  stopping: boolean
  settled: boolean
  code: number | null
  error?: Error
  timedOut: boolean
  waiters: Set<() => void>
  closers: Set<() => void>
  onClose: (code: number | null) => void
  onError: (error: Error) => void
  onStdout: (chunk: Buffer) => void
  onStderr: (chunk: Buffer) => void
}

const waitForChild = (state: ChildOwner, closeOnly: boolean = false): Effect.Effect<void> =>
  Effect.callback((resume) => {
    if (closeOnly ? state.closed : state.settled) {
      resume(Effect.void)
      return
    }
    const listeners = closeOnly ? state.closers : state.waiters
    const complete = () => resume(Effect.void)
    listeners.add(complete)
    return Effect.sync(() => {
      listeners.delete(complete)
    })
  })

const waitForStoppedGroup = (state: ChildOwner): Effect.Effect<void> =>
  Effect.gen(function* () {
    const pid = state.child?.pid
    if (!pid) return yield* waitForChild(state, true)
    while (!state.closed || (yield* groupHasLiveMembersEffect(pid))) yield* Effect.sleep(20)
  })

const terminate = (state: ChildOwner, options: CiProcessOptions) =>
  Effect.uninterruptible(
    Effect.gen(function* () {
      const child = state.child
      if (!child || (state.error && !child.pid)) return
      if (state.stopping) return yield* waitForStoppedGroup(state)
      if (state.closed && (!child.pid || !(yield* groupHasLiveMembersEffect(child.pid)))) return
      state.stopping = true
      const signal = (kind: NodeJS.Signals) =>
        options.signalTreeFn || process.platform !== 'win32'
          ? hostSync(() => (options.signalTreeFn ?? signalTree)(child, kind))
          : Effect.gen(function* () {
              if (child.pid) yield* taskkillEffect(child.pid, 5_000)
              if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL')
            })
      yield* signal('SIGTERM')
      if (state.closed && (!child.pid || !(yield* groupHasLiveMembersEffect(child.pid)))) return
      yield* Effect.raceFirst(
        waitForStoppedGroup(state),
        ciDelay(options.gracePeriodMs ?? 5_000, options)
      )
      if (!state.closed || (child.pid && (yield* groupHasLiveMembersEffect(child.pid))))
        yield* signal('SIGKILL')
      yield* waitForStoppedGroup(state)
    })
  )

/** Own the child, timeout and process-tree termination until close, including caller interruption. */
export function runCiProcessEffect(options: CiProcessOptions) {
  return Effect.scoped(
    Effect.gen(function* () {
      const state = yield* Effect.acquireRelease(
        Effect.sync(() => {
          const owner: ChildOwner = {
            closed: false,
            stopping: false,
            settled: false,
            timedOut: false,
            code: null,
            waiters: new Set(),
            closers: new Set(),
            onClose: (code) => {
              owner.closed = true
              owner.settled = true
              owner.code = code
              for (const notify of owner.waiters) notify()
              for (const notify of owner.closers) notify()
            },
            onError: (error) => {
              owner.error = error
              owner.settled = true
              for (const notify of owner.waiters) notify()
            },
            onStdout: (chunk) => capture('stdout', chunk),
            onStderr: (chunk) => capture('stderr', chunk),
          }
          function capture(stream: 'stdout' | 'stderr', chunk: Buffer) {
            try {
              options.onChunk?.(stream, chunk)
            } catch (error) {
              owner.onError(error instanceof Error ? error : new Error(String(error)))
            }
          }
          return owner
        }),
        (owner) =>
          terminate(owner, options).pipe(
            Effect.orDie,
            Effect.ensuring(
              Effect.sync(() => {
                const child = owner.child
                child?.off('close', owner.onClose)
                child?.off('error', owner.onError)
                child?.stdout?.off('data', owner.onStdout)
                child?.stderr?.off('data', owner.onStderr)
                owner.waiters.clear()
                owner.closers.clear()
              })
            )
          )
      )
      yield* hostSync(() => {
        const child = (options.spawnProcess ?? spawn)(options.command, [...options.args], {
          cwd: options.cwd,
          env: options.env,
          stdio: options.inheritStdio ? 'inherit' : ['ignore', 'pipe', 'pipe'],
          detached: true,
        })
        state.child = child
        child.once('close', state.onClose)
        child.once('error', state.onError)
        child.stdout?.on('data', state.onStdout)
        child.stderr?.on('data', state.onStderr)
        options.onChild?.(child)
      })
      if (options.timeoutMs === Infinity) yield* waitForChild(state)
      else
        yield* Effect.raceFirst(
          Effect.gen(function* () {
            yield* waitForChild(state)
            // Once a timeout starts, let its diagnostics and cleanup finish even if
            // the child exits while the snapshot is being collected.
            if (state.timedOut) return yield* Effect.never
          }),
          Effect.gen(function* () {
            yield* ciDelay(options.timeoutMs, options)
            if (state.settled) return
            state.timedOut = true
            yield* hostSync(() => {
              if (state.child) options.onTimeout?.(state.child)
            })
            if (state.child && options.onTimeoutEffect) yield* options.onTimeoutEffect(state.child)
            yield* terminate(state, options)
          })
        )
      return { code: state.code, error: state.error, timedOut: state.timedOut }
    })
  )
}
