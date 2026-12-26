import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'

const read = (path) => readFileSync(new URL(`../../${path}`, import.meta.url), 'utf8')
const desktopWorkflow = read('tests/fixtures/retired-github-workflows/desktop.yml')
const versionGuardWorkflow = read(
  'tests/fixtures/retired-github-workflows/release-version-guard.yml'
)
const releaseConfig = JSON.parse(read('apps/desktop-electrobun/release-config.json'))
const releasePolicy = (name) =>
  JSON.parse(read(`apps/desktop-electrobun/release-policy/${name}.json`))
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

test('release-config names no GitHub release workflows; the local release mode runs in CI', () => {
  // The GitLab lane calls framework CLIs in local-release mode; it does not read releaseWorkflows.
  assert.equal(releaseConfig.releaseWorkflows, undefined)
  assert.match(read('.gitlab-ci.yml'), /adea-desktop-release daily/)
})

test('Stable moves by itself on a release merge to protected main, and holds when asked', () => {
  const stable = /^desktop-github-stable:\n((?:[ \t]+[^\n]*\n)+)/m.exec(read('.gitlab-ci.yml'))?.[1]
  assert.ok(stable)
  assert.match(stable, /name: github-public-installers/)
  assert.match(stable, /\$STABLE_PROMOTION_HELD == "true"\n\s+when: never/)
  const main =
    /if: [^\n]*\$CI_COMMIT_REF_PROTECTED == "true" && \$CI_COMMIT_BRANCH == \$CI_DEFAULT_BRANCH([^\n]*)\n\s+when: (\w+)/g
  const rules = [...stable.matchAll(main)]
  assert.deepEqual(
    rules.map((rule) => rule[2]),
    ['on_success', 'manual']
  )
  assert.ok(rules[0][1].includes("$CI_COMMIT_MESSAGE =~ /^Merge branch 'release-please--/"))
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

test('the Windows daily publishes the standalone Setup EXE beside the Setup ZIP, as a raw download', () => {
  // The framework's Windows job builds <installer minus .zip>.exe when dailyRequiredDownloadAssets
  // lists it; the platform pair and the update descriptors stay the Setup ZIP and the archive.
  const [installer, archive] = releaseConfig.platforms['windows-x64']
  assert.equal(installer, 'Cortana-{tag}-windows-x64-Setup.zip')
  assert.equal(archive, 'Cortana-{tag}-windows-x64.tar.zst')
  assert.ok(releaseConfig.dailyRequiredDownloadAssets.includes(installer.replace(/\.zip$/, '.exe')))
  for (const name of ['daily-windows-x64.json', 'stable-windows-x64.json'])
    assert.deepEqual(releaseConfig.descriptors[name].allowedPayloads, [archive])
  for (const descriptor of Object.values(releaseConfig.descriptors))
    assert.ok(!descriptor.allowedPayloads.some((name) => name.endsWith('-Setup.exe')))
})

test('the staged download list and WinGet plan use the public installers', () => {
  const packages = releasePolicy('package-channels')
  const catalog = releasePolicy('stable-catalog')
  const rollout = releasePolicy('channel-rollout')
  assert.deepEqual(
    packages.downloads.map(({ artifact }) => artifact).toSorted(),
    releaseConfig.dailyRequiredDownloadAssets.toSorted()
  )
  assert.equal(rollout.windowsQualification.mirror.toLowerCase(), 'andrewm-f/cortana')
  const installer = packages.downloads.find(({ platform }) => platform === 'windows-x64').artifact
  assert.match(installer, /-Setup\.exe$/)
  assert.equal(packages.channels.winget.artifact, installer)
  assert.equal(catalog.winget.artifact, installer)
  assert.equal(rollout.channels.find(({ id }) => id === 'winget').asset, installer)
  for (const option of ['nestedInstaller', 'silent', 'silentWithProgress'])
    assert.ok(!(option in packages.channels.winget))
})

test('the generic release updater can advance both Bun workspace versions', () => {
  const config = JSON.parse(
    readFileSync(new URL('../../release-please-config.json', import.meta.url), 'utf8')
  )
  assert.ok(
    config['extra-files'].some((entry) => entry.path === 'bun.lock' && entry.type === 'generic')
  )
  const lock = readFileSync(new URL('../../bun.lock', import.meta.url), 'utf8')
  for (const workspace of ['apps/web']) {
    const declaration = new RegExp(`^    "${workspace}": \\{([\\s\\S]*?)^    \\},`, 'm').exec(lock)
    assert.ok(declaration, `missing locked workspace ${workspace}`)
    const version = JSON.parse(
      readFileSync(new URL(`../../${workspace}/package.json`, import.meta.url), 'utf8')
    ).version
    const marked = /^\s*"version": "([^"]+)",\s*\/\/ x-release-please-version\s*$/m.exec(
      declaration[1]
    )
    assert.ok(marked, `${workspace} version must retain its generic release-updater annotation`)
    assert.equal(marked[1], version, `${workspace} lock version must match its package`)
  }
})

test('the app and release tools resolve to the verified published pins', () => {
  const pins = JSON.parse(read('scripts/release/release-package-pins.json'))
  assert.deepEqual(Object.keys(pins).toSorted(), [
    '@adea-ai/app-framework',
    '@adea-ai/app-framework-release-tools',
  ])
  for (const pin of Object.values(pins)) {
    assert.match(pin.version, /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/)
    assert.match(pin.integrity, /^sha512-[A-Za-z0-9+/]{86}==$/)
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
  const source = readFileSync(
    new URL('../../tests/fixtures/retired-github-workflows/release.yml', import.meta.url),
    'utf8'
  )
  assert.match(source, /defer-publication: true/)
  assert.match(source, /prerelease: true/)
  const config = readFileSync(new URL('../../.github/code-foundry.yml', import.meta.url), 'utf8')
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
