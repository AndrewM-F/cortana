import { expect, test } from 'bun:test'
import { browserStep } from './browser-lifecycle.mjs'
import { runHostOperation } from './operation-effect.mjs'

test('browser interruption waits for the operation and reports close failure', async () => {
  const controller = new AbortController()
  const started = Promise.withResolvers()
  const cleanup = Promise.withResolvers()
  const failure = new Error('browser close failed')
  let operationSettled = false
  const browser = /** @type {import('playwright').Browser} */ (
    /** @type {unknown} */ ({ close: () => Promise.reject(failure) })
  )
  const operation = browserStep(
    browser,
    (signal) =>
      new Promise((resolve) => {
        signal.addEventListener(
          'abort',
          () => {
            cleanup.promise.then(() => {
              operationSettled = true
              resolve(undefined)
              return undefined
            })
          },
          { once: true }
        )
        started.resolve()
      })
  )
  const result = runHostOperation(operation, { signal: controller.signal })
  await started.promise
  controller.abort()
  cleanup.resolve()
  await expect(result).rejects.toBe(failure)
  expect(operationSettled).toBe(true)
})
