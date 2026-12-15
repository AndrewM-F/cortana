import { spawn } from 'node:child_process'
import { Effect } from 'effect'
import { hostSync } from './operation-effect.mjs'

/** @param {import('node:child_process').ChildProcess} child @param {NodeJS.Signals} signal */
export function signalTree(child, signal) {
  try {
    if (child.pid) process.kill(-child.pid, signal)
  } catch {
    child.kill(signal)
  }
}

/** @typedef {{setTimeoutFn?: typeof setTimeout, clearTimeoutFn?: typeof clearTimeout}} ClockOptions */
/** @param {number} milliseconds @param {ClockOptions} [options] @returns {Effect.Effect<void>} */
export function ciDelay(milliseconds, options = {}) {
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

/**
 * @typedef {ClockOptions & {
 * command: string, args: readonly string[], cwd?: string | URL, env?: NodeJS.ProcessEnv,
 * timeoutMs: number, gracePeriodMs?: number, spawnProcess?: typeof spawn,
 * signalTreeFn?: typeof signalTree,
 * onChild?: (child: import('node:child_process').ChildProcess) => void,
 * onChunk?: (stream: 'stdout' | 'stderr', chunk: Buffer) => void,
 * onTimeout?: (child: import('node:child_process').ChildProcess) => void
 * }} CiProcessOptions
 */
/** @typedef {{child?: import('node:child_process').ChildProcess, closed: boolean, stopping: boolean, settled: boolean, code: number | null, error?: Error, timedOut: boolean, waiters: Set<() => void>, closers: Set<() => void>, onClose: (code: number | null) => void, onError: (error: Error) => void, onStdout: (chunk: Buffer) => void, onStderr: (chunk: Buffer) => void}} ChildOwner */

/** @param {ChildOwner} state @param {boolean} [closeOnly] @returns {Effect.Effect<void>} */
const waitForChild = (state, closeOnly = false) =>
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

/** @param {ChildOwner} state @param {CiProcessOptions} options */
const terminate = (state, options) =>
  Effect.uninterruptible(
    Effect.gen(function* () {
      const child = state.child
      if (!child || state.closed || (state.error && !child.pid)) return
      if (state.stopping) return yield* waitForChild(state, true)
      state.stopping = true
      const signal = options.signalTreeFn ?? signalTree
      yield* hostSync(() => signal(child, 'SIGTERM'))
      if (state.closed) return
      yield* Effect.raceFirst(
        waitForChild(state, true),
        ciDelay(options.gracePeriodMs ?? 5_000, options)
      )
      if (!state.closed) yield* hostSync(() => signal(child, 'SIGKILL'))
      yield* waitForChild(state, true)
    })
  )

/** Own the child, timeout and process-tree termination until close, including caller interruption. @param {CiProcessOptions} options */
export function runCiProcessEffect(options) {
  return Effect.scoped(
    Effect.gen(function* () {
      const state = yield* Effect.acquireRelease(
        Effect.sync(() => {
          /** @type {ChildOwner} */
          const owner = {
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
          /** @param {'stdout' | 'stderr'} stream @param {Buffer} chunk */
          function capture(stream, chunk) {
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
          stdio: ['ignore', 'pipe', 'pipe'],
          detached: true,
        })
        state.child = child
        child.once('close', state.onClose)
        child.once('error', state.onError)
        child.stdout?.on('data', state.onStdout)
        child.stderr?.on('data', state.onStderr)
        options.onChild?.(child)
      })
      yield* Effect.raceFirst(
        waitForChild(state),
        Effect.gen(function* () {
          yield* ciDelay(options.timeoutMs, options)
          if (state.settled) return
          state.timedOut = true
          yield* hostSync(() => {
            if (state.child) options.onTimeout?.(state.child)
          })
          yield* terminate(state, options)
        })
      )
      return { code: state.code, error: state.error, timedOut: state.timedOut }
    })
  )
}
