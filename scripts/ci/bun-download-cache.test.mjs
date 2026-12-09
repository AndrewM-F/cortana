import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'

for (const name of ['m7-visual-evidence', 'knowledge-accessibility']) {
  test(`${name} restores package downloads before install and has a reachable trusted default-branch writer`, () => {
    const source = readFileSync(
      new URL(`../../tests/fixtures/retired-github-workflows/${name}.yml`, import.meta.url),
      'utf8'
    )
    const start = source.indexOf('      - name: Restore Bun package downloads\n')
    assert.ok(start >= 0)
    const install = source.indexOf('run: bun install --frozen-lockfile', start)
    const save = source.indexOf('      - name: Save Bun package downloads\n', start)
    assert.ok(install > start && save > install)
    const end = source.indexOf('\n      - name:', save + 1)
    const cache = source.slice(start, end === -1 ? undefined : end)
    assert.match(cache, /actions\/cache\/restore@[a-f0-9]{40}/)
    assert.match(cache, /actions\/cache\/save@[a-f0-9]{40}/)
    assert.equal((cache.match(/path: ~\/\.bun\/install\/cache/g) ?? []).length, 2)
    assert.doesNotMatch(cache, /node_modules/)
    assert.match(cache, /runner\.os.*runner\.arch.*1\.4\.5.*hashFiles\('bun\.lock'\)/)
    assert.ok(source.slice(0, source.indexOf('\njobs:')).includes('push:'))
    assert.ok(cache.includes("github.event_name == 'push'"))
    assert.match(
      cache,
      /github\.ref == format\('refs\/heads\/\{0\}', github\.event\.repository\.default_branch\)/
    )
    assert.match(cache, /steps\.bun-downloads\.outputs\.cache-hit != 'true'/)
    assert.match(cache, /key: \$\{\{ steps\.bun-downloads\.outputs\.cache-primary-key \}\}/)
  })
}
