import { Effect } from 'effect'
import { hostIo, hostSync, timeoutPreservingDefects } from './operation-effect.mjs'

/** @typedef {(input: string, options: RequestInit) => Promise<Response>} PublicationFetch */

/** @param {Response | undefined} response */
function discard(response) {
  if (response?.body && !response.body.locked) void response.body.cancel().catch(() => {})
}

/**
 * @template A
 * @param {string} url
 * @param {RequestInit} options
 * @param {(response: Response) => Effect.Effect<A, import('./operation-effect.mjs').HostOperationFailure, import('effect').Scope.Scope>} use
 * @param {{timeoutMs?: number, fetchImpl?: PublicationFetch}} [configuration]
 */
export function withPublicationResponse(
  url,
  options,
  use,
  { timeoutMs = 300_000, fetchImpl = fetch } = {}
) {
  const request = Effect.gen(function* () {
    // Register custody before dispatch, so a fetch ignoring cancellation cannot leak its late body.
    const owner = yield* Effect.acquireRelease(
      Effect.sync(() => ({
        controller: new AbortController(),
        closed: false,
        response: /** @type {Response | undefined} */ (undefined),
      })),
      (owned) =>
        Effect.sync(() => {
          owned.closed = true
          owned.controller.abort()
          discard(owned.response)
        })
    )
    const response = yield* hostIo(() =>
      fetchImpl(url, {
        redirect: 'error',
        ...options,
        signal: options.signal
          ? AbortSignal.any([options.signal, owner.controller.signal])
          : owner.controller.signal,
      }).then((received) => {
        if (owner.closed) discard(received)
        else owner.response = received
        return received
      })
    )
    return yield* use(response)
  }).pipe(Effect.scoped)
  return timeoutPreservingDefects(request, {
    duration: timeoutMs,
    orElse: () =>
      hostSync(() => {
        throw new Error('Release request timed out')
      }),
  })
}

/** @param {Response} response */
export function publicationJson(response) {
  return Effect.gen(function* () {
    if (!response.body) return yield* hostSync(() => /** @type {unknown} */ (JSON.parse('')))
    const reader = yield* publicationReader(response.body)
    /** @type {Uint8Array[]} */
    const chunks = []
    let length = 0
    for (;;) {
      const next = yield* hostIo(() => reader.read())
      if (next.done) break
      chunks.push(next.value)
      length += next.value.byteLength
    }
    return yield* hostSync(
      () =>
        /** @type {unknown} */ (JSON.parse(new TextDecoder().decode(Buffer.concat(chunks, length))))
    )
  })
}

/** @param {ReadableStream<Uint8Array>} body */
export function publicationReader(body) {
  return Effect.acquireRelease(
    hostSync(() => body.getReader()),
    (reader) =>
      Effect.sync(() => {
        // Releasing custody must not depend on a remote stream acknowledging cancellation.
        void reader.cancel().catch(() => {})
        reader.releaseLock()
      })
  )
}
