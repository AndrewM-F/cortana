import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

const config = JSON.parse(readFileSync(new URL('../../renovate.json', import.meta.url), 'utf8'))

test('first-party cascades bump supported ranges even within an existing caret range', () => {
  const rule = config.packageRules.find((item) => item.groupName === 'adea-ai design system')
  assert.ok(rule)
  assert.equal(rule.rangeStrategy, 'bump')
  assert.equal(rule.minimumReleaseAge, null)
  assert.deepEqual(rule.schedule, ['at any time'])
  assert.ok(rule.matchPackageNames.includes('!@adea-ai/app-framework'))
  assert.deepEqual(config.extends, ['local>88688115'])
  assert.notEqual(config.automerge, true)
})

test('the framework package and reusable workflow pins remain one coordinated update', () => {
  const rule = config.packageRules.find((item) =>
    item.matchPackageNames?.includes('@adea-ai/app-framework')
  )
  assert.ok(rule)
  assert.equal(rule.enabled, false)
  assert.ok(rule.matchPackageNames.includes('adea-ai/app-framework'))
})

test('ordinary dependency cadence cannot constrain urgent security or manual resolutions', () => {
  assert.equal(config.minimumReleaseAge, undefined)
  const ordinary =
    "$not(isVulnerabilityAlert = true or isLockFileMaintenance = true or updateType = 'lockFileMaintenance')"
  for (const group of ['external non-major dependencies', 'external major dependencies']) {
    const rule = config.packageRules.find((item) => item.groupName === group)
    assert.ok(rule)
    assert.deepEqual(rule.matchPackageNames, ['!@adea-ai/**', '!adea-ai/**'])
    assert.deepEqual(rule.matchJsonata, [ordinary])
    assert.equal(rule.minimumReleaseAge, undefined)
  }
  const bunfig = readFileSync(new URL('../../bunfig.toml', import.meta.url), 'utf8')
  assert.doesNotMatch(bunfig, /^\s*minimumReleaseAge(?:Excludes)?\s*=/m)
})
