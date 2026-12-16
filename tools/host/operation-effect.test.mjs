import { expect, test } from 'bun:test'
import { Effect } from 'effect'
import {
  hostNative,
  hostSync,
  runHostCli,
  runHostOperation,
  timeoutPreservingDefects,
} from './operation-effect.mjs'

test('a pre-aborted host operation does not start', async () => {
  const controller = new AbortController()
  controller.abort()
  let started = false
  const operation = Effect.sync(() => {
    started = true
  })

  await expect(runHostOperation(operation, { signal: controller.signal })).rejects.toThrow(
    'Host operation interrupted'
  )
  expect(started).toBe(false)
})

/** @param {(signal: AbortSignal) => unknown} rejection */
async function interruptNative(rejection) {
  const controller = new AbortController()
  const ready = Promise.withResolvers()
  const operation = hostNative(
    (signal) =>
      new Promise((_resolve, reject) => {
        signal.addEventListener('abort', () => reject(rejection(signal)), { once: true })
        ready.resolve()
      })
  )
  const result = runHostOperation(operation, { signal: controller.signal })
  await ready.promise
  controller.abort()
  return result
}

test('native interruption waits for and reports an unexpected cleanup failure', async () => {
  const failure = new Error('cleanup failed')
  await expect(interruptNative(() => failure)).rejects.toBe(failure)
})

test('native interruption retains the normal cancellation error', async () => {
  await expect(interruptNative((signal) => signal.reason)).rejects.toThrow(
    'Host operation interrupted'
  )
})

test('CLI interruption does not hide an unexpected failure', async () => {
  const previousExitCode = process.exitCode
  const failure = new Error('cleanup failed')
  try {
    await expect(
      runHostCli(async () => {
        process.emit('SIGTERM', 'SIGTERM')
        throw failure
      })
    ).rejects.toBe(failure)
  } finally {
    process.exitCode = previousExitCode ?? 0
  }
})

test('CLI interruption retains exit code 130 for ordinary cancellation', async () => {
  const previousExitCode = process.exitCode
  try {
    const result = await runHostCli(async (signal) => {
      process.emit('SIGTERM', 'SIGTERM')
      throw signal.reason
    })
    expect(result).toBeUndefined()
    expect(process.exitCode).toBe(130)
  } finally {
    process.exitCode = previousExitCode ?? 0
  }
})

test('CLI reports a Windows export interruption as cancellation', async () => {
  const previousExitCode = process.exitCode
  try {
    await runHostCli(async () => {
      process.emit('SIGTERM', 'SIGTERM')
      throw new Error('Windows source export interrupted.')
    })
    expect(process.exitCode).toBe(130)
  } finally {
    process.exitCode = previousExitCode ?? 0
  }
})

test('timeout reports an interrupted scope cleanup defect', async () => {
  const failure = new Error('timed cleanup failed')
  const operation = Effect.scoped(
    Effect.gen(function* () {
      yield* Effect.acquireRelease(Effect.succeed(undefined), () => Effect.die(failure))
      return yield* Effect.never
    })
  )
  const timed = timeoutPreservingDefects(operation, {
    duration: 20,
    orElse: () => Effect.die(new Error('timed out')),
  })
  await expect(Effect.runPromise(timed)).rejects.toThrow('timed cleanup failed')
})

test('timeout keeps its normal failure when cleanup succeeds', async () => {
  const timed = timeoutPreservingDefects(Effect.never, {
    duration: 1,
    orElse: () => Effect.die(new Error('timed out')),
  })
  await expect(Effect.runPromise(timed)).rejects.toThrow('timed out')
})

test('cleanup defects remain visible when the operation also fails', async () => {
  const original = new Error('operation failed')
  const cleanup = new Error('cleanup failed')
  const operation = Effect.scoped(
    Effect.gen(function* () {
      yield* Effect.acquireRelease(Effect.succeed(undefined), () => Effect.die(cleanup))
      return yield* hostSync(() => {
        throw original
      })
    })
  )
  await expect(runHostOperation(operation)).rejects.toBe(cleanup)
})

test('a scoped operation failure keeps its original error when cleanup succeeds', async () => {
  const original = new Error('operation failed')
  const operation = Effect.scoped(
    Effect.gen(function* () {
      yield* Effect.acquireRelease(Effect.succeed(undefined), () => Effect.void)
      return yield* hostSync(() => {
        throw original
      })
    })
  )
  await expect(runHostOperation(operation)).rejects.toBe(original)
})

test('timeout preserves the final cleanup defect when multiple finalizers fail', async () => {
  const first = new Error('first finalizer')
  const cleanup = new Error('last cleanup')
  const operation = Effect.scoped(
    Effect.gen(function* () {
      yield* Effect.acquireRelease(Effect.succeed(undefined), () => Effect.die(cleanup))
      return yield* Effect.onInterrupt(Effect.never, () => Effect.die(first))
    })
  )
  const timed = timeoutPreservingDefects(operation, {
    duration: 20,
    orElse: () => Effect.die(new Error('timed out')),
  })
  await expect(Effect.runPromise(timed)).rejects.toThrow('last cleanup')
})
