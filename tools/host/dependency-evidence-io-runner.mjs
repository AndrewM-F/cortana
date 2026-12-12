import { Effect } from 'effect'
import { readBoundedEffect, untilInterruptedEffect } from './dependency-evidence-io.mjs'

/** @template T @param {() => PromiseLike<T>} operation @param {AbortSignal | undefined} signal @param {() => void} [cancel] */
export function untilInterrupted(operation, signal, cancel) {
  return Effect.runPromise(untilInterruptedEffect(operation, signal, cancel))
}

/** @param {Response} response @param {number} maxBytes @param {string} label @param {AbortSignal | undefined} signal */
export function readBounded(response, maxBytes, label, signal) {
  return Effect.runPromise(readBoundedEffect(response, maxBytes, label, signal))
}
