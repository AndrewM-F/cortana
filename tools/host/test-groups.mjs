import { Effect } from 'effect'
import { hostNative, runHostOperation } from './operation-effect.mjs'

const WEB_SOURCE = /^apps[\\/]web[\\/]src[\\/]/

/**
 * Keep API-mock suites in their own Bun process while grouping pure tests to
 * amortize process startup. The shared group's scripts, tooling and desktop
 * suites stay together in one process, as before; its apps/web/src component
 * suites (Happy DOM, no shared files) are dealt round-robin into
 * `webChunks` further groups so they run side by side instead of one after
 * another. The returned order is stable for reproducible output and
 * deterministic debugging when the concurrency cap is one.
 */
/** @param {readonly string[]} tests @param {Iterable<string>} isolatedNames @param {number} [webChunks] */
export function buildTestGroups(tests, isolatedNames, webChunks = 1) {
  const isolated = new Set(isolatedNames)
  const shared = tests.filter((test) => !isolated.has(test.split(/[\\/]/).pop() ?? ''))
  /** @type {string[][]} */
  const chunks = Array.from({ length: Math.max(1, webChunks) }, () => [])
  const web = shared.filter((test) => WEB_SOURCE.test(test))
  web.forEach((test, index) => chunks[index % chunks.length].push(test))
  const sharedGroups =
    webChunks > 1 ? [shared.filter((test) => !WEB_SOURCE.test(test)), ...chunks] : [shared]
  return [
    ...sharedGroups,
    ...tests.filter((test) => isolated.has(test.split(/[\\/]/).pop() ?? '')).map((test) => [test]),
  ].filter((group) => group.length > 0)
}

/** @template A, E, R @param {string[][]} groups @param {number} maxParallel @param {Iterable<string>} exclusiveNames @param {(group: string[], index: number) => Effect.Effect<A, E, R>} runGroup */
export function runScheduledGroupsEffect(groups, maxParallel, exclusiveNames, runGroup) {
  return Effect.gen(function* () {
    const exclusive = new Set(exclusiveNames)
    const indexes = groups.map((_, index) => index)
    /** @param {number} index */
    const isExclusive = (index) =>
      groups[index].some((test) => exclusive.has(test.split(/[\\/]/).pop() ?? ''))
    const light = indexes.filter((index) => !isExclusive(index))
    /** @type {A[]} */
    const results = Array(groups.length)
    yield* Effect.forEach(
      light,
      (index) =>
        runGroup(groups[index], index).pipe(
          Effect.tap((result) =>
            Effect.sync(() => {
              results[index] = result
            })
          )
        ),
      { concurrency: Math.max(1, Math.min(maxParallel, light.length)), discard: true }
    )
    for (const index of indexes.filter(isExclusive))
      results[index] = yield* runGroup(groups[index], index)
    return results
  })
}

/** @template A @param {string[][]} groups @param {number} maxParallel @param {Iterable<string>} exclusiveNames @param {(group: string[], index: number, signal?: AbortSignal) => Promise<A>} runGroup @param {{signal?: AbortSignal}} [options] */
export function runScheduledGroups(groups, maxParallel, exclusiveNames, runGroup, options) {
  return runHostOperation(
    runScheduledGroupsEffect(groups, maxParallel, exclusiveNames, (group, index) =>
      hostNative((signal) => runGroup(group, index, signal))
    ),
    options
  )
}
