import { Effect } from 'effect'
import { hostNative, runHostOperation } from './operation-effect.ts'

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
export function buildTestGroups(
  tests: readonly string[],
  isolatedNames: Iterable<string>,
  webChunks: number = 1
) {
  const isolated = new Set(isolatedNames)
  const shared = tests.filter((test) => !isolated.has(test.split(/[\\/]/).pop() ?? ''))
  const chunks: string[][] = Array.from({ length: Math.max(1, webChunks) }, () => [])
  const web = shared.filter((test) => WEB_SOURCE.test(test))
  web.forEach((test, index) => chunks[index % chunks.length].push(test))
  const sharedGroups =
    webChunks > 1 ? [shared.filter((test) => !WEB_SOURCE.test(test)), ...chunks] : [shared]
  return [
    ...sharedGroups,
    ...tests.filter((test) => isolated.has(test.split(/[\\/]/).pop() ?? '')).map((test) => [test]),
  ].filter((group) => group.length > 0)
}

export function runScheduledGroupsEffect<A, E, R>(
  groups: string[][],
  maxParallel: number,
  exclusiveNames: Iterable<string>,
  runGroup: (group: string[], index: number) => Effect.Effect<A, E, R>
) {
  return Effect.gen(function* () {
    const exclusive = new Set(exclusiveNames)
    const indexes = groups.map((_, index) => index)
    const isExclusive = (index: number) =>
      groups[index].some((test) => exclusive.has(test.split(/[\\/]/).pop() ?? ''))
    const light = indexes.filter((index) => !isExclusive(index))
    const results: A[] = Array(groups.length)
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

export function runScheduledGroups<A>(
  groups: string[][],
  maxParallel: number,
  exclusiveNames: Iterable<string>,
  runGroup: (group: string[], index: number, signal?: AbortSignal) => Promise<A>,
  options?: { signal?: AbortSignal }
) {
  return runHostOperation(
    runScheduledGroupsEffect(groups, maxParallel, exclusiveNames, (group, index) =>
      hostNative((signal) => runGroup(group, index, signal))
    ),
    options
  )
}
