import { availableParallelism } from 'node:os'

// Four child processes are a safe default for Happy DOM and packaging tests;
// resource-heavy suites are scheduled exclusively regardless. Callers can
// raise or lower this explicitly for different runner characteristics.
const DEFAULT_MAX_PARALLEL = 4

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

/**
 * Resolve the process-level concurrency cap. An explicit
 * CORTANA_TEST_MAX_PARALLEL is useful for local debugging and wins outright.
 * Otherwise cap at DEFAULT_MAX_PARALLEL and the visible cores, and, when CI
 * publishes its CPU quota in ADEA_CI_CPUS, at that quota too:
 * availableParallelism() reports the host's cores, not the container quota,
 * so a 2-CPU job on a large host would otherwise start four Bun groups.
 */
export function resolveMaxParallel(groupCount, env = process.env, cpus = availableParallelism()) {
  if (groupCount < 1) return 0
  const value = env.CORTANA_TEST_MAX_PARALLEL
  if (value !== undefined) {
    const parsed = Number(value)
    if (!Number.isInteger(parsed) || parsed < 1) {
      throw new Error('CORTANA_TEST_MAX_PARALLEL must be a positive integer')
    }
    return Math.min(groupCount, parsed)
  }
  let cap = Math.min(DEFAULT_MAX_PARALLEL, cpus)
  const quota = env.ADEA_CI_CPUS
  if (quota !== undefined && quota !== '') {
    // A quota may be fractional (cgroup cpu.max style); a fraction of a core
    // still runs one group.
    const parsed = Number(quota)
    if (!Number.isFinite(parsed) || parsed <= 0) {
      throw new Error('ADEA_CI_CPUS must be a positive number')
    }
    cap = Math.min(cap, Math.floor(parsed))
  }
  return Math.min(groupCount, Math.max(1, cap))
}
