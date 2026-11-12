import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const path = (file) => fileURLToPath(new URL(`../${file}`, import.meta.url))
const read = (file) => readFileSync(path(file), 'utf8')
const ci = Bun.YAML.parse(read('.gitlab-ci.yml'))
const jobs = Bun.YAML.parse(read('.gitlab/desktop-release.yml'))
const base = jobs['.desktop-release-job']
const mac = jobs['.desktop-release']
const daily = jobs['desktop-daily:macos-arm64']
const linux = jobs['desktop-daily:linux-x64']
const stable = jobs['desktop-stable']

test('the desktop release jobs are included from the pipeline', () => {
  assert.ok(ci.include.some((entry) => entry.local === '.gitlab/desktop-release.yml'))
})

test('desktop releases run only in an enabled release tag pipeline, one at a time', () => {
  assert.deepEqual(mac.extends, ['.adea-macos', '.desktop-release-job'])
  assert.deepEqual(linux.extends, ['.adea-linux', '.desktop-release-job'])
  assert.equal(base.interruptible, false)
  assert.equal(base.resource_group, 'desktop-release')
  for (const job of [base, stable]) {
    assert.equal(job.rules.length, 1)
    const rule = job.rules[0].if
    assert.ok(rule.startsWith('$CI_COMMIT_TAG =~ /^v[0-9]+\\.[0-9]+\\.[0-9]+$/'))
    assert.ok(rule.includes('$DESKTOP_RELEASE_ENABLED == "true"'))
    assert.ok(!rule.includes('||'))
  }
  assert.equal(daily.extends, '.desktop-release')
  assert.equal(daily.rules, undefined)
  assert.equal(linux.rules, undefined)
})

test('the linux-x64 daily builds in an x86-64 container, releasing as the unprivileged user', () => {
  assert.deepEqual(linux.tags, ['linux-x64', 'tests'])
  assert.deepEqual(linux.image.docker, { platform: '$ADEA_RUNNER_PLATFORM', user: 'root' })
  assert.equal(linux.variables.ADEA_RUNNER_PLATFORM, 'linux/amd64')
  assert.ok(!linux.before_script.join('\n').includes('adea-desktop-release'))
  assert.equal(linux.script.length, 1)
  assert.ok(linux.script[0].startsWith('setpriv --reuid=ci --regid=ci --init-groups '))
  assert.ok(
    linux.script[0].endsWith(
      "bun install --frozen-lockfile && node_modules/.bin/adea-desktop-release daily'"
    )
  )
})

test("releases run the framework's adea-desktop-release for the Electrobun app", () => {
  assert.deepEqual(base.variables, {
    DESKTOP_RELEASE_APP_DIR: 'apps/desktop-electrobun',
    ADEA_APP_RENDERER: 'native',
  })
  const app = JSON.parse(read('apps/desktop-electrobun/package.json'))
  assert.equal(
    app.scripts['release:preflight'],
    'bash ../../scripts/desktop-release-hooks.sh preflight'
  )
  assert.equal(
    app.scripts['release:extend-plan'],
    'bash ../../scripts/desktop-release-hooks.sh extend-plan'
  )
})

test('the daily publishes before promotion, and promotion can be held', () => {
  const install = 'bun install --frozen-lockfile'
  assert.deepEqual(daily.script, [install, 'node_modules/.bin/adea-desktop-release daily'])
  assert.deepEqual(stable.script, [install, 'node_modules/.bin/adea-desktop-release stable'])
  // Stable waits for the Linux daily without depending on its success.
  assert.deepEqual(stable.needs, [
    'desktop-daily:macos-arm64',
    { job: 'desktop-daily:linux-x64', optional: true },
  ])
  assert.equal(stable.rules[0].when, 'always')
  assert.ok(stable.rules[0].if.includes('$STABLE_PROMOTION_HELD != "true"'))
})

test('the release hooks parse and never trace the add-on key', () => {
  assert.equal(spawnSync('bash', ['-n', path('scripts/desktop-release-hooks.sh')]).status, 0)
  const script = read('scripts/desktop-release-hooks.sh')
  assert.doesNotMatch(script, /set -[a-z]*x|set -o xtrace/)
  // The key is decoded only into the environment of the process that signs with it.
  const uses = script.split('\n').filter((line) => /\$[A-Z_]+_KEY_B64"/.test(line))
  assert.equal(uses.length, 2)
  for (const line of uses) assert.match(line, /^\s*[A-Z_]+="\$\(b64d "\$[A-Z_]+_KEY_B64"\)" /)
})
