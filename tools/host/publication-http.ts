import { Effect } from 'effect'
import { hostIo, hostSync, timeoutPreservingDefects } from './operation-effect.ts'
import type { HostOperationFailure } from './operation-effect.ts'
import type { Scope } from 'effect'

export type PublicationFetch = (input: string, options: RequestInit) => Promise<Response>

function discard(response: Response | undefined) {
  if (response?.body && !response.body.locked) void response.body.cancel().catch(() => {})
}

export function withPublicationResponse<A>(
  url: string,
  options: RequestInit,
  use: (response: Response) => Effect.Effect<A, HostOperationFailure, Scope.Scope>,
  {
    timeoutMs = 300_000,
    fetchImpl = fetch,
  }: { timeoutMs?: number; fetchImpl?: PublicationFetch } = {}
) {
  const request = Effect.gen(function* () {
    // Register custody before dispatch, so a fetch ignoring cancellation cannot leak its late body.
    const owner = yield* Effect.acquireRelease(
      Effect.sync(() => ({
        controller: new AbortController(),
        closed: false,
        response: undefined as Response | undefined,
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

export function publicationJson(response: Response) {
  return Effect.gen(function* () {
    if (!response.body) return yield* hostSync(() => JSON.parse('') as unknown)
    const reader = yield* publicationReader(response.body)
    const chunks: Uint8Array[] = []
    let length = 0
    for (;;) {
      const next = yield* hostIo(() => reader.read())
      if (next.done) break
      chunks.push(next.value)
      length += next.value.byteLength
    }
    return yield* hostSync(
      () => JSON.parse(new TextDecoder().decode(Buffer.concat(chunks, length))) as unknown
    )
  })
}

export function publicationReader(body: ReadableStream<Uint8Array>) {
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
