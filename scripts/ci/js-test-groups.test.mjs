import { expect, test } from 'bun:test'

import { buildTestGroups, resolveMaxParallel, runScheduledGroups } from './js-test-groups.mjs'

test('buildTestGroups keeps the shared group first and isolates API-mock suites', () => {
  const groups = buildTestGroups(
    ['apps/web/src/App.test.tsx', 'apps/web/src/api.test.ts', 'scripts/helper.test.mjs'],
    new Set(['App.test.tsx'])
  )

  expect(groups).toEqual([
    ['apps/web/src/api.test.ts', 'scripts/helper.test.mjs'],
    ['apps/web/src/App.test.tsx'],
  ])
})

test('resolveMaxParallel honors an explicit bounded override', () => {
  expect(resolveMaxParallel(9, { CORTANA_TEST_MAX_PARALLEL: '2' })).toBe(2)
  expect(resolveMaxParallel(1, { CORTANA_TEST_MAX_PARALLEL: '9' })).toBe(1)
  expect(() => resolveMaxParallel(9, { CORTANA_TEST_MAX_PARALLEL: '0' })).toThrow(
    'CORTANA_TEST_MAX_PARALLEL must be a positive integer'
  )
  // The explicit override is a deliberate choice, so the CI quota does not clamp it.
  expect(resolveMaxParallel(9, { CORTANA_TEST_MAX_PARALLEL: '3', ADEA_CI_CPUS: '1' }, 16)).toBe(3)
})

test('resolveMaxParallel caps the default at the CI CPU quota', () => {
  expect(resolveMaxParallel(9, {}, 16)).toBe(4)
  expect(resolveMaxParallel(9, {}, 2)).toBe(2)
  expect(resolveMaxParallel(9, { ADEA_CI_CPUS: '2' }, 16)).toBe(2)
  expect(resolveMaxParallel(9, { ADEA_CI_CPUS: '3.5' }, 16)).toBe(3)
  expect(resolveMaxParallel(9, { ADEA_CI_CPUS: '0.5' }, 16)).toBe(1)
  expect(resolveMaxParallel(9, { ADEA_CI_CPUS: '8' }, 16)).toBe(4)
  expect(resolveMaxParallel(9, { ADEA_CI_CPUS: '8' }, 2)).toBe(2)
  expect(resolveMaxParallel(1, { ADEA_CI_CPUS: '8' }, 16)).toBe(1)
  expect(resolveMaxParallel(9, { ADEA_CI_CPUS: '' }, 16)).toBe(4)
  expect(() => resolveMaxParallel(9, { ADEA_CI_CPUS: '0' }, 16)).toThrow(
    'ADEA_CI_CPUS must be a positive number'
  )
  expect(() => resolveMaxParallel(9, { ADEA_CI_CPUS: 'two' }, 16)).toThrow(
    'ADEA_CI_CPUS must be a positive number'
  )
})

test('buildTestGroups deals shared web suites into chunks beside the other shared suites', () => {
  const groups = buildTestGroups(
    [
      'apps/web/src/a.test.tsx',
      'apps/web/src/App.test.tsx',
      'apps/web/src/b.test.tsx',
      'apps/web/src/c.test.tsx',
      'apps/web/tooling/t.test.ts',
      'scripts/helper.test.mjs',
    ],
    new Set(['App.test.tsx']),
    2
  )

  expect(groups).toEqual([
    ['apps/web/tooling/t.test.ts', 'scripts/helper.test.mjs'],
    ['apps/web/src/a.test.tsx', 'apps/web/src/c.test.tsx'],
    ['apps/web/src/b.test.tsx'],
    ['apps/web/src/App.test.tsx'],
  ])
})

test('runScheduledGroups pools light suites, then runs resource-heavy suites alone', async () => {
  const groups = [
    ['shared.test.ts'],
    ['App.desktop.test.tsx'],
    ['small-a.test.ts'],
    ['small-b.test.ts'],
    ['sourceJobs.test.ts'],
  ]
  const durations = [30, 1, 5, 5, 1]
  const events = []
  let running = 0
  let peak = 0
  const results = await runScheduledGroups(
    groups,
    2,
    new Set(['App.desktop.test.tsx', 'sourceJobs.test.ts']),
    async (group, index) => {
      running += 1
      peak = Math.max(peak, running)
      events.push(`start ${index}`)
      await Bun.sleep(durations[index])
      events.push(`end ${index}`)
      running -= 1
      return group[0]
    }
  )

  expect(results).toEqual(groups.map((group) => group[0]))
  expect(peak).toBe(2)
  // small-b starts when small-a ends, without waiting for the long shared group.
  expect(events.indexOf('start 3')).toBeLessThan(events.indexOf('end 0'))
  // Heavy suites start only after every light suite ended, one at a time.
  expect(events.slice(-4)).toEqual(['start 1', 'end 1', 'start 4', 'end 4'])
})

test('a failed group cancels its peers and waits for their cleanup before rejecting', async () => {
  const bothStarted = Promise.withResolvers()
  const failFirst = Promise.withResolvers()
  const peerInterrupted = Promise.withResolvers()
  const peerFinished = Promise.withResolvers()
  const calls = []
  let peerCleaned = false
  let settled = false
  const pending = runScheduledGroups(
    [['first.test.ts'], ['peer.test.ts'], ['exclusive.test.ts']],
    2,
    new Set(['exclusive.test.ts']),
    (_group, index, signal) => {
      calls.push(index)
      if (calls.length === 2) bothStarted.resolve()
      if (index === 0) return failFirst.promise
      signal.addEventListener('abort', () => peerInterrupted.resolve(), { once: true })
      return peerFinished.promise.then(() => {
        peerCleaned = true
        return index
      })
    }
  ).finally(() => {
    settled = true
  })
  const failed = pending.then(
    () => undefined,
    (error) => error
  )
  await bothStarted.promise
  failFirst.reject(new Error('group failed'))
  await peerInterrupted.promise
  expect(settled).toBe(false)
  expect(peerCleaned).toBe(false)
  peerFinished.resolve()
  expect((await failed)?.message).toBe('group failed')
  expect(peerCleaned).toBe(true)
  expect(calls).toEqual([0, 1])
})
