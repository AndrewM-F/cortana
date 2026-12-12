import { availableParallelism } from 'node:os'
import { Data, Effect } from 'effect'

const DEFAULT_MAX_PARALLEL = 4

class InvalidParallelism extends Data.TaggedError('InvalidParallelism') {
  /** @param {string} message */
  constructor(message) {
    super({ message })
  }
}

/** @param {number} groupCount @param {NodeJS.ProcessEnv} [env] @param {number} [cpus] */
export function resolveMaxParallelEffect(groupCount, env, cpus) {
  return Effect.gen(function* () {
    const settings = yield* Effect.sync(() => env ?? process.env)
    const cores = yield* Effect.sync(() => cpus ?? availableParallelism())
    if (groupCount < 1) return 0
    const value = settings.CORTANA_TEST_MAX_PARALLEL
    if (value !== undefined) {
      const parsed = Number(value)
      if (!Number.isInteger(parsed) || parsed < 1)
        return yield* new InvalidParallelism('CORTANA_TEST_MAX_PARALLEL must be a positive integer')
      return Math.min(groupCount, parsed)
    }
    let cap = Math.min(DEFAULT_MAX_PARALLEL, cores)
    const quota = settings.ADEA_CI_CPUS
    if (quota !== undefined && quota !== '') {
      const parsed = Number(quota)
      if (!Number.isFinite(parsed) || parsed <= 0)
        return yield* new InvalidParallelism('ADEA_CI_CPUS must be a positive number')
      cap = Math.min(cap, Math.floor(parsed))
    }
    return Math.min(groupCount, Math.max(1, cap))
  })
}
