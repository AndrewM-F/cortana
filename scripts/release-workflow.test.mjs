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
      version: '0.66.4',
      integrity:
        'sha512-HT7P8STdHlzE/8J/1rSZqzdcdNMhPcl5ZrHF05F75J6cQVj4LzRrx2GWFWJqjxvyWIDLZp+EiZhk2RpIEhDETw==',
    },
    '@adea-ai/app-framework-release-tools': {
      version: '0.13.0',
      integrity:
        'sha512-Np+1Ck/W/QfzW6YdJkl3FidjDESKbnoJzlXM6zcN3NQONatSnP7cy7nUhnhnpgTV8azMmplIHTEokSwtN4HiuQ==',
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

test('Cortana ARM64 installer candidates have no publishing context and use protected native source', () => {
  const circle = read('.circleci/config.yml')
  const workflows = circle.slice(circle.indexOf('\nworkflows:\n'))
  const candidate = job(workflows, 'linux-arm64-candidate')
  assert.match(candidate, /equal: \[main, << pipeline\.git\.branch >>\]/)
  assert.match(candidate, /equal: \['', << pipeline\.git\.tag >>\]/)
  assert.match(candidate, /pipeline\.git\.branch\.is_default/)
  assert.match(candidate, /Merge branch 'ci\/stage-cortana-linux-arm64-packages' into 'main'/)
  assert.match(candidate, /- desktop-linux-arm64-candidate/)
  assert.doesNotMatch(candidate, /context:/)
  for (const live of ['release', 'desktop-release', 'headless-release'])
    assert.match(job(workflows, live), /not: << pipeline\.parameters\.linux_arm64_candidate >>/)
  assert.match(job(workflows, 'release'), /not: \*first-arm64-candidate/)
  const builder = job(
    circle.slice(0, circle.indexOf('\nworkflows:\n')),
    'desktop-linux-arm64-candidate'
  )
  assert.match(builder, /resource_class: arm\.large/)
  assert.match(builder, /- checkout-release-main/)
  assert.match(builder, /- store_artifacts:/)
  assert.doesNotMatch(builder, /context:|adea-desktop-release|release-feed|release-setup/)
  const script = read('scripts/desktop-linux-arm64-candidate.sh')
  assert.match(script, /Linux\/aarch64/)
  assert.match(script, /refs\/remotes\/origin\/main/)
  assert.match(script, /--frozen-lockfile/)
  assert.match(script, /stable-linux-arm64-Cortana\.tar\.zst/)
  assert.match(script, /dist\/private-linux-format-producer\.js/)
})

test('candidate packaging uses Cortana’s version, launcher and separate native input digests', () => {
  const manifest = JSON.parse(read('linux-format-build.json'))
  assert.equal(manifest.releaseConfig, 'apps/desktop-electrobun/release-config.json')
  assert.equal(releaseConfig.versionSource.path, 'apps/web/package.json')
  const policies = Object.values(manifest.policies).map((path) => JSON.parse(read(path)))
  assert.equal(policies.length, 2)
  for (const input of policies) {
    assert.equal(input.renderer, 'native')
    assert.equal(input.policy.bundleRoot, releaseConfig.appName)
    assert.equal(input.policy.desktopId, releaseConfig.appId)
    assert.equal(input.policy.launcher, 'bin/launcher')
    assert.equal(input.policy.icon, releaseConfig.archPackage.icon)
    assert.ok(input.policy.dependencies.includes('libwebkit2gtk-4.1-0'))
    assert.deepEqual(input.policy.debSetuid, [])
    assert.match(input.appimagetoolSha256, /^[0-9a-f]{64}$/)
    assert.match(input.runtimeSha256, /^[0-9a-f]{64}$/)
  }
  assert.notEqual(policies[0].appimagetoolSha256, policies[1].appimagetoolSha256)
  assert.notEqual(policies[0].runtimeSha256, policies[1].runtimeSha256)
})

test('the fresh ARM64 install smoke requires the same-workflow pair and does not authorize release', () => {
  const circle = read('.circleci/config.yml')
  const workflowStart = circle.indexOf('\nworkflows:\n')
  const lane = job(circle.slice(workflowStart), 'linux-arm64-candidate')
  assert.match(
    lane,
    /- desktop-linux-arm64-install-smoke:\s+requires: \[desktop-linux-arm64-candidate\]/
  )
  assert.doesNotMatch(lane, /context:/)
  const installer = job(circle.slice(0, workflowStart), 'desktop-linux-arm64-install-smoke')
  assert.match(installer, /resource_class: arm\.medium/)
  assert.match(installer, /- checkout-release-main/)
  assert.match(installer, /- attach_workspace:\s+at: \/tmp\/cortana-linux-arm64-candidate/)
  assert.doesNotMatch(installer, /release-feed|release-setup|install.*build-essential/)
  const action = read('scripts/desktop-linux-arm64-install-smoke.sh')
  assert.match(action, /releaseAuthorized == false/)
  assert.match(action, /\.sourceSha == \$source/)
  assert.match(action, /sha256sum "\$f"/)
  assert.match(action, /sudo apt-get install -y --no-install-recommends "\$deb"/)
  assert.match(action, /apt-get purge -y cortana-desktop/)
  assert.match(action, /APPIMAGE_EXTRACT_AND_RUN=1/)
  assert.match(action, /bash scripts\/run-linux-desktop-smoke-session\.sh/)
  const session = read('scripts/run-linux-desktop-smoke-session.sh')
  assert.match(session, /XDG_RUNTIME_DIR="\$session\/runtime"/)
  assert.match(session, /gnome-keyring-daemon --unlock --components=secrets/)
  assert.match(session, /secret-tool store/)
  assert.match(session, /secret-tool lookup/)
  assert.match(session, /secret-tool clear/)
  assert.match(action, /\.desktop_version == \$version/)
  assert.match(action, /releaseAuthorized:false/)
  assert.match(action, /extract-and-run-after-debian-runtime-prerequisites/)
  assert.match(action, /appImageInheritedPackageVersions/)
  assert.match(action, /appImageFreshBaselineVerified:false/)
  assert.match(action, /appImageFuseVerified:false/)
  assert.match(action, /upgradeVerified:false/)
})

test('the consumed Pacman activation cannot dispatch again', () => {
  const config = Bun.YAML.parse(read('.circleci/config.yml'))
  assert.equal(config.workflows['cortana-pacman-091-once'], undefined)
  assert.equal(config.jobs['cortana-pacman-091-prepare'], undefined)
  assert.equal(config.jobs['cortana-pacman-091-activate'], undefined)
})

test('the Windows candidate exports on owned Linux and its isolated builder does not publish', () => {
  const circle = read('.circleci/config.yml')
  const point = circle.indexOf('\nworkflows:\n')
  const workflows = circle.slice(point)
  const candidate = job(workflows, 'windows-exe-candidate')
  assert.match(candidate, /equal: \[main, << pipeline\.git\.branch >>\]/)
  assert.match(candidate, /equal: \['', << pipeline\.git\.tag >>\]/)
  assert.match(candidate, /Merge branch 'fix\/cortana-windows-gui-linker' into 'main'/)
  assert.match(candidate, /windows-candidate-exe:\s+requires: \[windows-candidate-source\]/)
  assert.doesNotMatch(candidate, /context:/)
  for (const live of ['release', 'desktop-release', 'headless-release'])
    assert.match(job(workflows, live), /not: << pipeline\.parameters\.windows_exe_candidate >>/)
  assert.match(job(workflows, 'release'), /not: \*first-windows-exe-candidate/)
  const jobs = circle.slice(0, point)
  const source = job(jobs, 'windows-candidate-source')
  assert.match(source, /machine: true\s+resource_class: adea-ai\/linux/)
  assert.match(source, /- checkout-release-main/)
  assert.match(source, /--expected-sha "\$CIRCLE_SHA1"/)
  assert.match(source, /root: \/tmp\/cortana-windows-candidate-source\/<< pipeline\.id >>/)
  assert.match(source, /paths: \[source\.bundle, restore\.ps1, receipt\.json\]/)
  assert.match(source, /when: always[\s\S]*- release-node-cleanup/)
  assert.doesNotMatch(source, /image:|context:|release-setup|release-feed/)
  const builder = job(jobs, 'windows-candidate-exe')
  assert.match(builder, /image: windows-server-2022-gui:current/)
  assert.match(builder, /resource_class: windows\.medium/)
  assert.match(builder, /- run: \*restore-windows-source/)
  assert.match(builder, /- store_artifacts:/)
  assert.doesNotMatch(builder, /- checkout|context:|release-setup|release-feed/)

  const script = read('scripts/stage-windows-exe-candidate.ps1')
  assert.match(script, /\$head -cne \$env:CIRCLE_SHA1/)
  assert.match(script, /\$env:PROCESSOR_ARCHITECTURE -cne 'AMD64'/)
  assert.match(script, /bun install --frozen-lockfile/)
  assert.match(script, /--cwd apps\/desktop-electrobun build:release/)
  assert.match(script, /build-windows-standalone \$profilePath \$tag \$members \$archivePath/)
  assert.match(script, /windows-candidate-inputs\.ps1/)
  assert.match(script, /Expand-ReleaseHutchSetup \$builtZip \$config\.appName \$members/)
  assert.match(script, /Get-ReleaseWindowsZig \$work/)
  assert.doesNotMatch(script, /zipfile|ziglang\.org/i)
  assert.match(script, /releaseAuthorized = \$false/)
  assert.match(script, /signed = \$false/)
  assert.match(script, /nativeClientInstallVerified = \$false/)
})
