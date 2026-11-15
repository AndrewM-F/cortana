import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const path = (file) => fileURLToPath(new URL(`../${file}`, import.meta.url))
const read = (file) => readFileSync(path(file), 'utf8')
const config = Bun.YAML.parse(read('.circleci/config.yml'))
const workflow = config.workflows['desktop-release']
const lane = config['job-groups']['desktop-release-lane']
const entry = (name) => lane.jobs.find((job) => name in job)[name]
const commands = (job) =>
  job.steps.flatMap((step) =>
    typeof step === 'string'
      ? []
      : Object.values(step).flatMap((v) => (v?.command ? [v.command] : []))
  )

test('GitLab no longer runs desktop release jobs', () => {
  assert.ok(!read('.gitlab-ci.yml').includes('desktop-release'))
})

test('Windows restores a verified local bundle instead of attempting private SSH checkout', () => {
  const source = config.jobs['windows-source']
  const windows = config.jobs['windows-acceptance']
  assert.deepEqual(source.steps[0], { checkout: { method: 'full' } })
  assert.ok(!windows.steps.some((step) => step === 'checkout' || step.checkout))
  assert.equal(windows.steps[0].attach_workspace.at, 'C:\\cortana-ci-source')
  assert.deepEqual(config.workflows['windows-acceptance'].jobs, [
    'windows-source',
    { 'windows-acceptance': { requires: ['windows-source'] } },
  ])
  assert.ok(!source.context && !windows.context)
  const restore = commands(windows)[0]
  assert.match(restore, /\$receipt\.contract -cne 'cortana\.ci-source\.v1'/)
  assert.ok(restore.indexOf('Get-FileHash') < restore.indexOf('& $helper'))
  assert.match(commands(windows)[1], /restore-windows-source\.test\.ps1/)
})

test('desktop releases run only for release tags, one release job at a time', () => {
  assert.deepEqual(workflow.when, {
    matches: { pattern: '^v[0-9]+\\.[0-9]+\\.[0-9]+$', value: '<< pipeline.git.tag >>' },
  })
  // CircleCI takes serial-group only on workflow invocations, and one key at most once per
  // workflow, so the whole lane is a job group serialized as a unit.
  assert.deepEqual(workflow.jobs, [
    {
      'desktop-release-lane': {
        'serial-group': '<< pipeline.project.slug >>/desktop-release',
        filters: { tags: { only: '/^v[0-9]+\\.[0-9]+\\.[0-9]+$/' } },
      },
    },
  ])
  assert.doesNotMatch(read('.circleci/config.yml'), /^    serial-group:/m)
  for (const job of lane.jobs) {
    const [name, settings] = Object.entries(job)[0]
    assert.ok(config.jobs[name])
    assert.equal(settings.filters.tags.only, '/^v[0-9]+\\.[0-9]+\\.[0-9]+$/')
  }
  // Jobs that write the feed's shared files run one after another, never side by side.
  assert.deepEqual(entry('desktop-daily-linux').requires, [
    { 'desktop-daily-macos': ['success', 'failed', 'canceled'] },
  ])
})

test('macOS builds on Apple silicon and linux-x64 natively, never emulated', () => {
  assert.ok(config.jobs['desktop-daily-macos'].macos)
  assert.ok(config.jobs['desktop-daily-macos'].resource_class.startsWith('m4pro.'))
  const linux = config.jobs['desktop-daily-linux']
  assert.ok(linux.machine.image.startsWith('ubuntu-'))
  assert.ok(!linux.resource_class.includes('arm'))
})

test("releases run the framework's adea-desktop-release for the Electrobun app", () => {
  for (const name of ['desktop-daily-macos', 'desktop-daily-linux', 'desktop-stable'])
    assert.deepEqual(config.jobs[name].environment, {
      DESKTOP_RELEASE_APP_DIR: 'apps/desktop-electrobun',
      ADEA_APP_RENDERER: 'native',
    })
  const steps = config.commands['release-setup'].steps
  const setup = steps.flatMap((step) => (step.run ? [step.run.command ?? step.run] : []))
  // mise and bun's download cache are reused per architecture while what pins them is unchanged.
  const cacheKeys = steps.flatMap((step) => (step.save_cache ? [step.save_cache.key] : []))
  assert.deepEqual(cacheKeys, [
    'release-mise-v1-{{ arch }}-v2026.11.5-{{ checksum ".mise.toml" }}',
    'release-bun-v1-{{ arch }}-{{ checksum "bun.lock" }}',
  ])
  assert.ok(setup.some((command) => command.includes('CI_COMMIT_TAG=\\"$CIRCLE_TAG\\"')))
  // Descriptor signing takes only a positive integer run id, never the workflow id (a UUID).
  assert.ok(setup.some((command) => command.includes('CI_PIPELINE_ID=\\"$CIRCLE_BUILD_NUM\\"')))
  assert.ok(!setup.some((command) => command.includes('CIRCLE_WORKFLOW_ID')))
  assert.ok(setup.includes('bun install --frozen-lockfile'))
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

test('the dailies get the key contexts, and stable waits for Linux without needing it', () => {
  for (const name of ['desktop-daily-macos', 'desktop-daily-linux']) {
    assert.ok(commands(config.jobs[name]).includes('node_modules/.bin/adea-desktop-release daily'))
    assert.deepEqual(entry(name).context, [
      'release-feed',
      'cortana-desktop-release',
      'release-please',
    ])
  }
  assert.ok(
    commands(config.jobs['desktop-stable']).includes(
      'node_modules/.bin/adea-desktop-release stable'
    )
  )
  // release-please carries GITLAB_RELEASE_TOKEN, which links the published files on the release.
  assert.deepEqual(entry('desktop-stable').context, ['release-feed', 'release-please'])
  assert.deepEqual(entry('desktop-stable').requires, [
    'desktop-daily-macos',
    { 'desktop-daily-linux': ['success', 'failed', 'canceled'] },
  ])
})

test('the release hooks parse and never trace the add-on key', () => {
  assert.equal(spawnSync('bash', ['-n', path('scripts/desktop-release-hooks.sh')]).status, 0)
  const script = read('scripts/desktop-release-hooks.sh')
  assert.doesNotMatch(script, /set -[a-z]*x|set -o xtrace/)
  assert.match(script, /sign-model-catalog\.mjs/)
  assert.match(script, /model-catalog-v1\.json/)
  // The key is decoded only into the environment of each signing process.
  const uses = script.split('\n').filter((line) => /\$[A-Z_]+_KEY_B64"/.test(line))
  assert.equal(uses.length, 4)
  for (const line of uses) assert.match(line, /^\s*[A-Z_]+="\$\(b64d "\$[A-Z_]+_KEY_B64"\)" /)
})
