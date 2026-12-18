import { Cause, Data, Effect, Exit, Option, Result } from 'effect'
import { open } from 'node:fs/promises'

export class HostOperationFailure extends Data.TaggedError('HostOperationFailure')<{
  original: unknown
}> {
  constructor(original: unknown) {
    super({ original })
  }
}

/** Wait for the losing operation before selecting the timeout error, so cleanup defects survive. */
export function timeoutPreservingDefects<A, E, R, E2>(
  operation: Effect.Effect<A, E, R>,
  options: { duration: number; orElse: () => Effect.Effect<A, E2, R> }
) {
  return Effect.suspend(() => {
    let defect: unknown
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

export function hostIo<A>(operation: () => PromiseLike<A>) {
  return Effect.tryPromise({ try: operation, catch: (error) => new HostOperationFailure(error) })
}

export function hostSync<A>(operation: () => A) {
  return Effect.try({ try: operation, catch: (error) => new HostOperationFailure(error) })
}

export function hostResource<A, Resource>(
  acquire: Effect.Effect<Resource, HostOperationFailure>,
  use: (resource: Resource) => Effect.Effect<A, HostOperationFailure>,
  release: (resource: Resource) => Effect.Effect<void>
) {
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

export function runHostOperation<A>(
  program: Effect.Effect<A, HostOperationFailure>,
  options?: { signal?: AbortSignal }
): Promise<A> {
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

export function hostNative<A>(
  operation: (signal: AbortSignal) => Promise<A>
): Effect.Effect<A, HostOperationFailure> {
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

/** Read in bounded chunks so interruption can close the handle before returning. */
export async function readHostBytes(path: string, signal: AbortSignal) {
  signal.throwIfAborted()
  const file = await open(path, 'r')
  try {
    const chunks: Buffer[] = []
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

export async function readHostText(path: string, signal: AbortSignal) {
  return (await readHostBytes(path, signal)).toString('utf8')
}

export async function runHostCli<A>(operation: (signal: AbortSignal) => Promise<A>) {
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
