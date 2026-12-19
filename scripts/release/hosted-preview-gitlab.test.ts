import { createHash } from 'node:crypto'
import { test } from 'bun:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

const ci = Bun.YAML.parse(readFileSync(new URL('../../.gitlab-ci.yml', import.meta.url), 'utf8'))

test('a preview tag cannot select any legacy R2, mirror or Stable job', () => {
  const refusePreview = { if: '$DESKTOP_GITHUB_UNSIGNED_PREVIEW == "1"', when: 'never' }
  for (const job of ['.desktop-release-lane', 'desktop-stable', 'desktop-github-installers']) {
    assert.deepEqual(ci[job].rules[0], refusePreview, job)
    assert.ok(ci[job].rules.slice(1).some((rule) => rule.if?.includes('$CI_COMMIT_TAG')))
  }
  for (const job of [
    'desktop-daily-linux',
    'desktop-prepare-mlx:macos',
    'desktop-daily:macos-arm64',
    'desktop-daily-windows',
  ]) {
    assert.ok(ci[job].extends.includes('.desktop-release-lane'), job)
    assert.equal(ci[job].rules, undefined, job)
  }
})

test('release routing is pinned without setting any project arming flags in source', () => {
  const findOnlyInclude = (expected: string) => {
    const matches = ci.include.filter(({ file }) => [file].flat().includes(expected))
    assert.equal(matches.length, 1, expected)
    assert.equal(matches[0].file, expected)
    assert.equal(matches[0].project, '$ADEA_FACTORY_CI_TEMPLATES_PROJECT')
    return matches[0]
  }
  const release = findOnlyInclude('templates/release.yml')
  const preview = findOnlyInclude('templates/desktop-github-preview.yml')
  const route = ci.include.find(({ file }) => file === 'templates/factory-route.yml')
  assert.ok(route, 'the shared runtime route must be present')
  assert.equal(route.project, release.project)
  assert.equal(route.ref, 'ef5cc9fb432a9df1bd1682b886f26ff8474364a1')
  const reviewedReleaseTemplate = '19c146aae7824b16e5cbf8c41b7f1d118c8c3463'
  const reviewedPublishTemplate = 'bc03c161241909ef1af794821063a711f2a6a6eb'
  const reviewedRuntimeHelper = '14d49bd42360a8630b8cc176d5c5ffed89364deb'
  assert.equal(release.ref, reviewedReleaseTemplate)
  assert.equal(preview.ref, reviewedPublishTemplate)
  assert.equal(ci.release.variables.RELEASE_TOOLING_REF, reviewedRuntimeHelper)
  assert.ok(
    ci.release.script.some(
      (step) =>
        typeof step === 'string' &&
        step.includes(`[ "\${RELEASE_TOOLING_REF:-}" = "${reviewedRuntimeHelper}" ]`)
    ),
    'the release job must reject runtime refs other than the reviewed helper'
  )
  for (const key of ['DESKTOP_GITHUB_RELEASE_ENABLED', 'DESKTOP_GITHUB_UNSIGNED_PREVIEW']) {
    assert.equal(ci.variables?.[key], undefined)
    assert.equal(ci.release.variables[key], undefined)
  }
})

test('shared protected release vendor and age pins match the reviewed Suite bytes', () => {
  const directory = new URL('hosted-envelope/', import.meta.url)
  const provenance = readFileSync(new URL('PROVENANCE.md', directory), 'utf8')
  assert.match(provenance, /3fc9ee954abb7b2c880484183ba9dee13d110ef1/)
  const lines = [
    ...provenance.matchAll(
      /^- (?:shadow|qualification\/fleet)\/([^:]+): SHA-256 ([a-f0-9]{64})$/gm
    ),
  ]
  assert.equal(lines.length, 7)
  for (const [, name, hash] of lines) {
    assert.equal(
      createHash('sha256')
        .update(readFileSync(new URL(name, directory)))
        .digest('hex'),
      hash
    )
  }
})
