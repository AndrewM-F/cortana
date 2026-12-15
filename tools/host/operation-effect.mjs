import { Cause, Data, Effect, Exit, Option, Result } from 'effect'

export class HostOperationFailure extends Data.TaggedError('HostOperationFailure') {
  /** @param {unknown} original */
  constructor(original) {
    super({ original })
  }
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
  return Effect.runPromiseExit(program, options).then((exit) => {
    if (Exit.isSuccess(exit)) return exit.value
    const failure = Cause.findErrorOption(exit.cause)
    if (Option.isSome(failure)) throw failure.value.original
    const defect = Cause.findDefect(exit.cause)
    if (Result.isSuccess(defect)) throw defect.success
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
        () => undefined
      )
    )
  })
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
    if (controller.signal.aborted) {
      process.exitCode = 130
      return undefined
    }
    throw error
  } finally {
    process.off('SIGINT', stop)
    process.off('SIGTERM', stop)
  }
}
