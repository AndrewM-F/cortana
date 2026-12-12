import { Data, Effect, Exit } from 'effect'

class DependencyEvidenceError extends Data.TaggedError('DependencyEvidenceError') {
  /** @param {string} message @param {unknown} [cause] */
  constructor(message, cause) {
    super({ message, cause })
  }
}

/** @param {AbortSignal | undefined} signal */
export function requireEvidence(signal) {
  if (signal?.aborted) throw new Error('Dependency release evidence interrupted')
}

/**
 * @template T
 * @param {() => PromiseLike<T>} operation
 * @param {AbortSignal | undefined} signal
 * @param {() => void} [cancel]
 * @returns {Effect.Effect<T, unknown>}
 */
export function untilInterruptedEffect(operation, signal, cancel = () => {}) {
  return Effect.callback((resume) => {
    let settled = false
    const cleanup = () => signal?.removeEventListener('abort', onAbort)
    /** @param {Effect.Effect<T, unknown>} result */
    const finish = (result) => {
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

/** @param {Response} response @param {number} maxBytes @param {string} label @param {AbortSignal | undefined} signal */
export function readBoundedEffect(response, maxBytes, label, signal) {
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
        /** @type {Uint8Array[]} */
        const chunks = []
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
