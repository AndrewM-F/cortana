import { writeFile } from 'node:fs/promises'
import { Effect } from 'effect'
import { hostNative, runHostOperation } from './operation-effect.ts'

export function writeDesignFixtureConfig(target: string, source: string, signal?: AbortSignal) {
  return runHostOperation(
    hostNative(() => writeFile(target, source, { flag: 'wx' })).pipe(Effect.as(target)),
    { signal }
  )
}
