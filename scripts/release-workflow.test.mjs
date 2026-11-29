import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'

const read = (path) => readFileSync(new URL(`../${path}`, import.meta.url), 'utf8')
const desktopWorkflow = read('.github/workflows/desktop.yml')
const versionGuardWorkflow = read('.github/workflows/release-version-guard.yml')
const releaseConfig = JSON.parse(read('apps/desktop-electrobun/release-config.json'))
function job(source, id) {
  const start = source.indexOf(`\n  ${id}:`)
  assert.notEqual(start, -1, `missing job ${id}`)
  const tail = source.slice(start + 1)
  const end = tail.slice(1).search(/\n  [A-Za-z_][A-Za-z0-9_-]*:\n/)
  return end === -1 ? tail : tail.slice(0, end + 1)
}

for (const [name, source, entryJob] of [
  ['desktop', desktopWorkflow, 'changes'],
  ['version guard', versionGuardWorkflow, 'release-version-guard'],
]) {
  test(`${name} checks rerun for new commits on ready PRs without allocating draft runners`, () => {
    const events = source.slice(
      source.indexOf('\n  pull_request:'),
      source.indexOf('\n  workflow_dispatch:')
    )
    assert.match(events, /ready_for_review/)
    assert.match(events, /synchronize/)
    assert.match(
      job(source, entryJob),
      /if: github\.event_name != 'pull_request' \|\| github\.event\.pull_request\.draft == false/
    )
  })
}

test('release-config names no GitHub release workflows; CircleCI runs the local release mode', () => {
  // GitHub Actions is off on the mirror. The CircleCI lane runs adea-desktop-release, which calls
  // the framework CLIs with --local and never reads releaseWorkflows.
  assert.equal(releaseConfig.releaseWorkflows, undefined)
  assert.match(read('.circleci/config.yml'), /adea-desktop-release daily/)
})

test('the packaged release driver guards Cortana’s full download cohort before going live', () => {
  assert.deepEqual(releaseConfig.dailyRequiredDownloadAssets, [
    'Cortana-{tag}-macos-arm64.dmg',
    'Cortana-{tag}-macos-x64.dmg',
    'Cortana-{tag}-windows-x64-Setup.exe',
    'Cortana-{tag}-linux-x64.AppImage',
    'Cortana-{tag}-linux-x64.deb',
    'Cortana-{tag}-linux-arm64.AppImage',
    'Cortana-{tag}-linux-arm64.deb',
  ])
  const driver = read('node_modules/@adea-ai/app-framework/ci/desktop-release.sh')
  const gate = 'feed_daily_downloads_ready release-config.json "$repo" "$tag"'
  const stableStart = driver.indexOf('if [ "$channel" = stable ]; then')
  const dailyStart = driver.indexOf('a daily publishes only from a release tag pipeline')
  assert.ok(stableStart >= 0 && dailyStart > stableStart)
  const stable = driver.slice(stableStart, dailyStart)
  const daily = driver.slice(dailyStart)
  for (const path of [stable, daily]) {
    assert.ok(path.indexOf(gate) >= 0)
    assert.ok(path.indexOf(gate) < path.indexOf('upload live'))
    assert.ok(path.indexOf('upload live') < path.indexOf('publish_pacman_repo "$tag"'))
  }
})

test('the generic release updater can advance both Bun workspace versions', () => {
  const config = JSON.parse(
    readFileSync(new URL('../release-please-config.json', import.meta.url), 'utf8')
  )
  assert.ok(
    config['extra-files'].some((entry) => entry.path === 'bun.lock' && entry.type === 'generic')
  )
  const lock = readFileSync(new URL('../bun.lock', import.meta.url), 'utf8')
  for (const workspace of ['apps/web']) {
    const declaration = new RegExp(`^    "${workspace}": \\{([\\s\\S]*?)^    \\},`, 'm').exec(lock)
    assert.ok(declaration, `missing locked workspace ${workspace}`)
    const version = JSON.parse(
      readFileSync(new URL(`../${workspace}/package.json`, import.meta.url), 'utf8')
    ).version
    const marked = /^\s*"version": "([^"]+)",\s*\/\/ x-release-please-version\s*$/m.exec(
      declaration[1]
    )
    assert.ok(marked, `${workspace} version must retain its generic release-updater annotation`)
    assert.equal(marked[1], version, `${workspace} lock version must match its package`)
  }
})

test('the app and release tools resolve to the verified published pins', () => {
  const pins = {
    '@adea-ai/app-framework': {
      version: '0.65.6',
      integrity:
        'sha512-33FdFJf98uJzD0Aajs1uIs3hQTVJobNzo0GJ80VE4OdTINctV6YXGyqlpyT1ihNwz525dqSGwlbFLoD9cH27kA==',
    },
    '@adea-ai/app-framework-release-tools': {
      version: '0.11.4',
      integrity:
        'sha512-MYriOQQ4Xqn+HIKNOt8xm0/eWFcXptr35/Toc8EkavkdDTZPHNVLDCXfzZOw2/faMWuCNJPdrNVkPN/1ubN9iA==',
    },
  }
  const manifests = [
    'package.json',
    'apps/web/package.json',
    'apps/desktop-electrobun/package.json',
  ]
  const lock = Bun.JSONC.parse(read('bun.lock'))
  for (const [name, pin] of Object.entries(pins)) {
    for (const manifest of manifests) {
      const source = JSON.parse(read(manifest))
      for (const field of ['dependencies', 'devDependencies']) {
        const spec = source[field]?.[name]
        if (spec !== undefined) assert.equal(spec, pin.version, `${manifest} must pin ${name}`)
      }
    }
    const entries = Object.entries(lock.packages).filter(
      ([key, entry]) =>
        (key === name || key.endsWith(`/${name}`)) && entry[0] === `${name}@${pin.version}`
    )
    assert.ok(entries.length > 0, `lock must resolve ${name}@${pin.version}`)
    for (const [, entry] of entries) assert.equal(entry[3], pin.integrity, `${name} integrity`)
  }
})

test('source version automation defers publication to desktop release finalization', () => {
  const source = readFileSync(new URL('../.github/workflows/release.yml', import.meta.url), 'utf8')
  assert.match(source, /defer-publication: true/)
  assert.match(source, /prerelease: true/)
  const config = readFileSync(new URL('../.github/code-foundry.yml', import.meta.url), 'utf8')
  assert.doesNotMatch(config, /^release_batching_soak_hours:/m)
  assert.doesNotMatch(config, /^release_batching_qualification_workflow:/m)
})

test('version guard cancels a superseded pull-request head but never a dispatch', () => {
  const concurrency = versionGuardWorkflow.slice(
    versionGuardWorkflow.indexOf('\nconcurrency:'),
    versionGuardWorkflow.indexOf('\njobs:')
  )
  assert.match(concurrency, /group: release-version-guard-\$\{\{ github\.event_name \}\}-/)
  assert.match(concurrency, /github\.event\.pull_request\.number \|\| github\.ref/)
  assert.match(concurrency, /cancel-in-progress: \$\{\{ github\.event_name == 'pull_request' \}\}/)
})
