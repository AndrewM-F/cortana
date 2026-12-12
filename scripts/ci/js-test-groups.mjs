export { resolveMaxParallel } from '../../tools/host/test-process-options-runner.mjs'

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
export function buildTestGroups(tests, isolatedNames, webChunks = 1) {
  const isolated = new Set(isolatedNames)
  const shared = tests.filter((test) => !isolated.has(test.split(/[\\/]/).pop()))
  const chunks = Array.from({ length: Math.max(1, webChunks) }, () => [])
  const web = shared.filter((test) => WEB_SOURCE.test(test))
  web.forEach((test, index) => chunks[index % chunks.length].push(test))
  const sharedGroups =
    webChunks > 1 ? [shared.filter((test) => !WEB_SOURCE.test(test)), ...chunks] : [shared]
  return [
    ...sharedGroups,
    ...tests.filter((test) => isolated.has(test.split(/[\\/]/).pop())).map((test) => [test]),
  ].filter((group) => group.length > 0)
}

/**
 * Run light groups in a pool of `maxParallel` slots, starting each as soon as
 * a slot frees (a batch used to wait for its slowest member, the long shared
 * group), then run resource-heavy groups one at a time. This avoids starving
 * Happy DOM and packaging fixtures while still parallelizing the independent
 * API-mock suites. Resolves the results in group order.
 */
export async function runScheduledGroups(groups, maxParallel, exclusiveNames, runGroup) {
  const exclusive = new Set(exclusiveNames)
  const isExclusive = (index) =>
    groups[index].some((test) => exclusive.has(test.split(/[\\/]/).pop()))
  const indexes = groups.map((_, index) => index)
  const light = indexes.filter((index) => !isExclusive(index))
  const results = Array(groups.length)
  let next = 0
  const worker = async () => {
    while (next < light.length) {
      const index = light[next++]
      results[index] = await runGroup(groups[index], index)
    }
  }
  await Promise.all(
    Array.from({ length: Math.max(1, Math.min(maxParallel, light.length)) }, worker)
  )
  for (const index of indexes.filter(isExclusive))
    results[index] = await runGroup(groups[index], index)
  return results
}
