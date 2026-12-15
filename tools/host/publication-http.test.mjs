import assert from 'node:assert/strict'
import test from 'node:test'
import { publicationJson, withPublicationResponse } from './publication-http.mjs'
import { runHostOperation } from './operation-effect.mjs'

test(
  'a timed-out publication fetch cancels a late body without dispatching again',
  { timeout: 1000 },
  async () => {
    const ready = Promise.withResolvers()
    /** @type {PromiseWithResolvers<Response>} */
    const pending = Promise.withResolvers()
    const cancelled = Promise.withResolvers()
    let calls = 0
    /** @type {AbortSignal | null | undefined} */
    let signal
    const fetchImpl = /** @type {import('./publication-http.mjs').PublicationFetch} */ (
      (_input, options) => {
        calls++
        signal = options?.signal
        ready.resolve(undefined)
        return pending.promise
      }
    )
    const operation = runHostOperation(
      withPublicationResponse('https://release.example.test/index', {}, publicationJson, {
        fetchImpl,
        timeoutMs: 5,
      })
    )
    const failed = assert.rejects(operation, /Release request timed out/)
    await ready.promise
    await failed
    assert.equal(signal?.aborted, true)
    pending.resolve(
      new Response(
        new ReadableStream({
          cancel() {
            cancelled.resolve(undefined)
          },
        })
      )
    )
    await cancelled.promise
    assert.equal(calls, 1)
  }
)

test(
  'a stalled JSON body releases its reader even when cancellation never settles',
  { timeout: 1000 },
  async () => {
    const cancelled = Promise.withResolvers()
    const body = new ReadableStream({
      cancel() {
        cancelled.resolve(undefined)
        return new Promise(() => {})
      },
    })
    const fetchImpl = /** @type {import('./publication-http.mjs').PublicationFetch} */ (
      () => Promise.resolve(new Response(body))
    )
    await assert.rejects(
      runHostOperation(
        withPublicationResponse('https://release.example.test/index', {}, publicationJson, {
          fetchImpl,
          timeoutMs: 5,
        })
      ),
      /Release request timed out/
    )
    await cancelled.promise
    assert.equal(body.locked, false)
  }
)

test('publication JSON preserves the response decoder treatment of a UTF-8 BOM', async () => {
  const body = '\ufeff{"ready":true}'
  const fetchImpl = /** @type {import('./publication-http.mjs').PublicationFetch} */ (
    () => Promise.resolve(new Response(body))
  )
  const result = await runHostOperation(
    withPublicationResponse('https://release.example.test/index', {}, publicationJson, {
      fetchImpl,
    })
  )
  assert.deepEqual(result, { ready: true })
})

test('a failed publication request preserves the original transport failure', async () => {
  const failure = new Error('synthetic transport refusal')
  const fetchImpl = /** @type {import('./publication-http.mjs').PublicationFetch} */ (
    () => Promise.reject(failure)
  )
  await assert.rejects(
    runHostOperation(
      withPublicationResponse('https://release.example.test/index', {}, publicationJson, {
        fetchImpl,
      })
    ),
    (error) => error === failure
  )
})
