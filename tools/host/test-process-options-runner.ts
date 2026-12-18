import { Effect } from 'effect'
import { snapshotProcessGroupEffect } from './process-snapshot.ts'
import { resolveMaxParallelEffect } from './test-parallelism.ts'

export function snapshotProcessGroup(processGroupId: number) {
  return Effect.runSync(snapshotProcessGroupEffect(processGroupId))
}

export function resolveMaxParallel(groupCount: number, env?: NodeJS.ProcessEnv, cpus?: number) {
  return Effect.runSync(resolveMaxParallelEffect(groupCount, env, cpus))
}
