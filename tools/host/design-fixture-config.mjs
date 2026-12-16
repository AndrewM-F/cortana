import { writeFile } from 'node:fs/promises'
import { Effect } from 'effect'
import { hostNative, runHostOperation } from './operation-effect.mjs'

/** @param {string} target @param {string} source @param {AbortSignal} [signal] */
export function writeDesignFixtureConfig(target, source, signal) {
  return runHostOperation(
    hostNative(() => writeFile(target, source, { flag: 'wx' })).pipe(Effect.as(target)),
    { signal }
  )
}
