import { Effect } from 'effect'
import { snapshotProcessGroupEffect } from './process-snapshot.mjs'
import { resolveMaxParallelEffect } from './test-parallelism.mjs'

/** @param {number} processGroupId */
export function snapshotProcessGroup(processGroupId) {
  return Effect.runSync(snapshotProcessGroupEffect(processGroupId))
}

/** @param {number} groupCount @param {NodeJS.ProcessEnv} [env] @param {number} [cpus] */
export function resolveMaxParallel(groupCount, env, cpus) {
  return Effect.runSync(resolveMaxParallelEffect(groupCount, env, cpus))
}
