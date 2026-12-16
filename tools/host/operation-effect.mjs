import { Cause, Data, Effect, Exit, Option, Result } from 'effect'
import { open } from 'node:fs/promises'

export class HostOperationFailure extends Data.TaggedError('HostOperationFailure') {
  /** @param {unknown} original */
  constructor(original) {
    super({ original })
  }
}

/** Wait for the losing operation before selecting the timeout error, so cleanup defects survive.
 * @template A, E, R, E2
 * @param {Effect.Effect<A, E, R>} operation
 * @param {{duration: number, orElse: () => Effect.Effect<A, E2, R>}} options
 */
export function timeoutPreservingDefects(operation, options) {
  return Effect.suspend(() => {
    /** @type {unknown} */
    let defect
    let hasDefect = false
    const watched = operation.pipe(
      Effect.onExit((exit) =>
        Effect.sync(() => {
          if (Exit.isFailure(exit)) {
            const defects = exit.cause.reasons.filter(Cause.isDieReason)
            if (defects.length) {
              defect = defects[defects.length - 1].defect
              hasDefect = true
            }
          }
        })
      )
    )
    const race = Effect.raceFirst(
      watched.pipe(Effect.map((value) => ({ timedOut: false, value }))),
      Effect.sleep(options.duration).pipe(Effect.map(() => ({ timedOut: true })))
    )
    return race.pipe(
      Effect.flatMap((result) => {
        if (hasDefect) return Effect.die(defect)
        return 'value' in result ? Effect.succeed(result.value) : options.orElse()
      }),
      Effect.onExit((exit) => {
        if (!hasDefect || (Exit.isFailure(exit) && Result.isSuccess(Cause.findDefect(exit.cause))))
          return Effect.void
        return Effect.die(defect)
      })
    )
  })
}

/** @template A @param {() => PromiseLike<A>} operation */
export function hostIo(operation) {
  return Effect.tryPromise({ try: operation, catch: (error) => new HostOperationFailure(error) })
}

/** @template A @param {() => A} operation */
export function hostSync(operation) {
  return Effect.try({ try: operation, catch: (error) => new HostOperationFailure(error) })
}

/**
 * @template A, Resource
 * @param {Effect.Effect<Resource, HostOperationFailure>} acquire
 * @param {(resource: Resource) => Effect.Effect<A, HostOperationFailure>} use
 * @param {(resource: Resource) => Effect.Effect<void>} release
 */
export function hostResource(acquire, use, release) {
  return Effect.gen(function* () {
    // The legacy finally block gave cleanup failure precedence over the operation's failure.
    const outcome = yield* Effect.acquireUseRelease(
      acquire,
      (resource) => Effect.exit(use(resource)),
      release
    )
    if (Exit.isFailure(outcome)) return yield* Effect.failCause(outcome.cause)
    return outcome.value
  })
}

/**
 * @template A
 * @param {Effect.Effect<A, HostOperationFailure>} program
 * @param {{ signal?: AbortSignal }} [options]
 * @returns {Promise<A>}
 */
export function runHostOperation(program, options) {
  if (options?.signal?.aborted) return Promise.reject(new Error('Host operation interrupted'))
  return Effect.runPromiseExit(program, options).then((exit) => {
    if (Exit.isSuccess(exit)) return exit.value
    // Scope finalizers can append a defect after the operation's failure. Surface
    // that last defect so a failed cleanup is not hidden by the original error.
    const defects = exit.cause.reasons.filter(Cause.isDieReason)
    if (defects.length) {
      const defect = defects[defects.length - 1].defect
      throw defect instanceof HostOperationFailure ? defect.original : defect
    }
    const failure = Cause.findErrorOption(exit.cause)
    if (Option.isSome(failure)) throw failure.value.original
    throw new Error('Host operation interrupted')
  })
}

/** @template A @param {(signal: AbortSignal) => Promise<A>} operation @returns {Effect.Effect<A, HostOperationFailure>} */
export function hostNative(operation) {
  return Effect.callback((resume, signal) => {
    let running
    try {
      running = operation(signal)
    } catch (error) {
      resume(Effect.fail(new HostOperationFailure(error)))
      return
    }
    void running.then(
      (value) => resume(Effect.succeed(value)),
      (error) => resume(Effect.fail(new HostOperationFailure(error)))
    )
    return Effect.promise(() =>
      running.then(
        () => undefined,
        (error) => {
          if (error === signal.reason || (error instanceof Error && error.name === 'AbortError'))
            return
          throw error
        }
      )
    )
  })
}

/** Read in bounded chunks so interruption can close the handle before returning.
 * @param {string} path @param {AbortSignal} signal
 */
export async function readHostBytes(path, signal) {
  signal.throwIfAborted()
  const file = await open(path, 'r')
  try {
    /** @type {Buffer[]} */
    const chunks = []
    let total = 0
    for (;;) {
      signal.throwIfAborted()
      const chunk = Buffer.allocUnsafe(64 * 1024)
      const { bytesRead } = await file.read(chunk, 0, chunk.length, null)
      if (!bytesRead) break
      chunks.push(chunk.subarray(0, bytesRead))
      total += bytesRead
    }
    signal.throwIfAborted()
    return Buffer.concat(chunks, total)
  } finally {
    await file.close()
  }
}

/** @param {string} path @param {AbortSignal} signal */
export async function readHostText(path, signal) {
  return (await readHostBytes(path, signal)).toString('utf8')
}

/** @template A @param {(signal: AbortSignal) => Promise<A>} operation */
export async function runHostCli(operation) {
  const controller = new AbortController()
  const stop = () => controller.abort()
  process.on('SIGINT', stop)
  process.on('SIGTERM', stop)
  try {
    return await operation(controller.signal)
  } catch (error) {
    if (
      controller.signal.aborted &&
      (error === controller.signal.reason ||
        (error instanceof Error &&
          (error.name === 'AbortError' ||
            [
              'Host operation interrupted',
              'Desktop staging interrupted',
              'Desktop resource staging interrupted',
              'Python bootstrap download interrupted',
              'Windows source export interrupted.',
            ].includes(error.message))))
    ) {
      process.exitCode = 130
      return undefined
    }
    throw error
  } finally {
    process.off('SIGINT', stop)
    process.off('SIGTERM', stop)
  }
}
