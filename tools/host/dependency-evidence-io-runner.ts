import { Effect } from 'effect'
import { readBoundedEffect, untilInterruptedEffect } from './dependency-evidence-io.ts'

export function untilInterrupted<T>(
  operation: () => PromiseLike<T>,
  signal: AbortSignal | undefined,
  cancel?: () => void
) {
  return Effect.runPromise(untilInterruptedEffect(operation, signal, cancel))
}

export function readBounded(
  response: Response,
  maxBytes: number,
  label: string,
  signal: AbortSignal | undefined
) {
  return Effect.runPromise(readBoundedEffect(response, maxBytes, label, signal))
}
