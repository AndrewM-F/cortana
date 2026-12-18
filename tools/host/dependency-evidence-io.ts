import { Data, Effect, Exit } from 'effect'

class DependencyEvidenceError extends Data.TaggedError('DependencyEvidenceError')<{
  message: string
  cause: unknown
}> {
  constructor(message: string, cause?: unknown) {
    super({ message, cause })
  }
}

export function requireEvidence(signal: AbortSignal | undefined) {
  if (signal?.aborted) throw new Error('Dependency release evidence interrupted')
}

export function untilInterruptedEffect<T>(
  operation: () => PromiseLike<T>,
  signal: AbortSignal | undefined,
  cancel: () => void = () => {}
): Effect.Effect<T, unknown> {
  return Effect.callback((resume) => {
    let settled = false
    const cleanup = () => signal?.removeEventListener('abort', onAbort)
    const finish = (result: Effect.Effect<T, unknown>) => {
      if (settled) return
      settled = true
      cleanup()
      resume(result)
    }
    const onAbort = () => {
      try {
        cancel()
        finish(Effect.fail(new DependencyEvidenceError('Dependency release evidence interrupted')))
      } catch (error) {
        finish(Effect.fail(error))
      }
    }
    if (signal?.aborted)
      finish(Effect.fail(new DependencyEvidenceError('Dependency release evidence interrupted')))
    else {
      signal?.addEventListener('abort', onAbort, { once: true })
      try {
        Promise.resolve(operation()).then(
          (value) => finish(Effect.succeed(value)),
          (error) => finish(Effect.fail(error))
        )
      } catch (error) {
        finish(Effect.fail(error))
      }
    }
    return Effect.sync(() => {
      cleanup()
      if (!settled) cancel()
    })
  })
}

export function readBoundedEffect(
  response: Response,
  maxBytes: number,
  label: string,
  signal: AbortSignal | undefined
) {
  return Effect.gen(function* () {
    const reader = yield* Effect.try({
      try: () => response.body?.getReader(),
      catch: (error) =>
        new DependencyEvidenceError(error instanceof Error ? error.message : String(error), error),
    })
    if (!reader) return new Uint8Array()
    let canceled = false
    const cancel = () => {
      if (canceled) return
      canceled = true
      // A stalled stream is not required to settle its cancellation callback.
      void reader.cancel().catch(() => {})
    }
    return yield* Effect.onExit(
      Effect.gen(function* () {
        const advertised = Number(response.headers.get('content-length'))
        if (advertised > maxBytes)
          return yield* new DependencyEvidenceError(
            `${label}: unexpected tarball size ${advertised}`
          )
        const chunks: Uint8Array[] = []
        let length = 0
        while (true) {
          const { done, value } = yield* untilInterruptedEffect(() => reader.read(), signal, cancel)
          if (done) break
          length += value.byteLength
          if (length > maxBytes)
            return yield* new DependencyEvidenceError(`${label}: unexpected tarball size ${length}`)
          chunks.push(value)
        }
        if (signal?.aborted)
          return yield* new DependencyEvidenceError('Dependency release evidence interrupted')
        return Buffer.concat(chunks, length)
      }),
      (exit) =>
        Effect.sync(() => {
          if (Exit.isFailure(exit)) cancel()
          reader.releaseLock()
        })
    )
  })
}
