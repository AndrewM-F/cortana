import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { spawnSync } from 'node:child_process'
import test from 'node:test'

const workflow = readFileSync(new URL('../.github/workflows/desktop.yml', import.meta.url), 'utf8')
const rootPackage = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'))

function job(id) {
  const start = workflow.indexOf(`\n  ${id}:\n`)
  assert.notEqual(start, -1, `missing job ${id}`)
  const tail = workflow.slice(start + 1)
  const end = tail.slice(1).search(/\n  [A-Za-z_][A-Za-z0-9_-]*:\n/)
  return end === -1 ? tail : tail.slice(0, end + 1)
}

function step(source, name) {
  const start = source.indexOf(`      - name: ${name}\n`)
  assert.notEqual(start, -1, `missing step ${name}`)
  const tail = source.slice(start)
  const end = tail.indexOf('\n      - name: ', 1)
  return end === -1 ? tail : tail.slice(0, end)
}

test('the lane runs for ready main PRs and manual dispatch with least privilege', () => {
  assert.match(workflow, /pull_request:\n[\s\S]*?branches: \[main\]/)
  assert.match(workflow, /types: \[ready_for_review, synchronize\]/)
  assert.match(workflow, /\n  workflow_dispatch:\n/)
  assert.doesNotMatch(workflow, /\n  push:|pull_request_target:/)
  assert.match(workflow, /^permissions:\n  contents: read\n/m)
  const lane = job('electrobun') + job('electrobun_release') + job('electrobun_aggregate')
  assert.doesNotMatch(lane, /secrets\./)
  assert.doesNotMatch(lane, /: write\b/)
  assert.match(job('electrobun'), /    permissions:\n      contents: read\n/)
  assert.match(job('electrobun_aggregate'), /    permissions: \{\}\n/)
  const header = job('electrobun').split('    steps:')[0]
  assert.match(header, /needs: changes\n/)
  assert.match(header, /needs\.changes\.outputs\.desktop == 'true'/)
  assert.match(header, /github\.event_name == 'workflow_dispatch'/)
  assert.match(header, /github\.event\.pull_request\.base\.ref == 'main'/)
  assert.match(
    header,
    /!startsWith\(github.event.pull_request.head.ref, 'release-please--branches--main'\)/
  )
})

test('every action is pinned to a full commit SHA', () => {
  const uses = [
    ...(job('electrobun') + job('electrobun_release') + job('electrobun_aggregate')).matchAll(
      /uses: (\S+)/g
    ),
  ].map((match) => match[1])
  assert.ok(uses.length > 0)
  for (const reference of uses) {
    if (reference.startsWith('./')) continue
    assert.match(reference, /^[\w.-]+\/[\w./-]+@[0-9a-f]{40}$/, reference)
  }
})

test('each OS builds the shell and smoke-launches it, Linux under a virtual display', () => {
  const shell = job('electrobun')
  for (const runner of ['macos-latest', 'windows-latest', 'ubuntu-24.04']) {
    assert.match(shell, new RegExp(`- runner: ${runner}\\n`), runner)
  }
  assert.match(shell, /fail-fast: false/)
  assert.match(shell, /runs-on: \$\{\{ matrix\.runner \}\}/)
  assert.match(shell, /timeout-minutes: \d+/)
  assert.doesNotMatch(shell, /continue-on-error/)
  assert.match(step(shell, 'Install dependencies'), /run: bun install --frozen-lockfile/)
  assert.match(
    step(shell, 'Build the Electrobun shell'),
    /run: bun run desktop:electrobun:build\n?$/
  )
  const launch = step(shell, 'Launch the built app and wait for the bridge')
  assert.match(launch, /xvfb-run -a dbus-run-session -- bun run desktop:electrobun:smoke/)
  assert.match(launch, /else\n\s+bun run desktop:electrobun:smoke/)
  assert.ok(
    shell.indexOf('Build the Electrobun shell') < shell.indexOf('Launch the built app'),
    'build before launch'
  )
  assert.equal(
    rootPackage.scripts['desktop:electrobun:smoke'],
    'bun run --cwd apps/desktop-electrobun smoke'
  )
})

test('the Rust cache covers the bridge and the runtime, keyed by toolchain, lockfiles and sources', () => {
  const cache = step(job('electrobun'), 'Cache Rust build artifacts')
  const key = cache.split('          key: >-\n')[1].split('\n')[0].trim()
  const restore = cache.split('          restore-keys: |\n')[1].trim().split('\n')[0]
  assert.match(cache, /\n            target\n            apps\/desktop\/core\/target\n/)
  assert.match(key, /electrobun-rust-v3-\$\{\{ github\.job \}\}-/)
  assert.ok(key.includes("'rust-toolchain.toml'"), key)
  for (const lockfile of ["'Cargo.lock'", "'apps/desktop/core/Cargo.lock'"])
    assert.ok(key.includes(lockfile), key)
  assert.ok(key.includes("hashFiles('apps/desktop/core/**', 'src/**', 'crates/**')"), key)
  assert.ok(key.startsWith(restore), 'restore is the build identity minus the source fingerprint')
  assert.doesNotMatch(key, /github\.(sha|run_id|run_attempt)/)
})

test('the desktop aggregate gates every lane and rejects unexpected skips', () => {
  const aggregate = job('electrobun_aggregate')
  assert.match(aggregate, /name: Electrobun \/ Desktop/)
  assert.match(
    aggregate,
    /needs:\s+\[changes, security_audit, desktop_test, desktop_clippy, electrobun, electrobun_release\]/
  )
  assert.match(aggregate, /!cancelled\(\)/)
  assert.match(aggregate, /github\.event\.pull_request\.draft == false/)
  assert.match(aggregate, /needs\.changes\.outputs\.desktop == 'true'/)
  assert.doesNotMatch(workflow, /\n  aggregate:\n|Tauri 2 \/ Linux/)
  for (const id of [
    'changes',
    'security_audit',
    'desktop_test',
    'desktop_clippy',
    'electrobun',
    'electrobun_release',
  ]) {
    assert.ok(aggregate.includes(`needs.${id}.result == 'failure'`), id)
    assert.ok(aggregate.includes(`needs.${id}.result == 'cancelled'`), id)
  }
  const run = step(aggregate, 'Require all selected desktop jobs to succeed').split(
    '        run: |\n'
  )[1]
  for (const results of ['success success', 'success skipped', 'failure success']) {
    const result = spawnSync('bash', ['-euo', 'pipefail', '-c', run], {
      env: { ...process.env, JOB_RESULTS: results },
    })
    assert.equal(result.status === 0, results === 'success success', results)
  }
})

test('each OS builds, stages and inspects the release payload without secrets', () => {
  const release = job('electrobun_release')
  const header = release.split('    steps:')[0]
  assert.match(header, /needs: changes\n/)
  assert.match(header, /needs\.changes\.outputs\.desktop == 'true'/)
  assert.match(header, /    permissions:\n      contents: read\n/)
  for (const [runner, platform] of [
    ['macos-latest', 'macos-arm64'],
    ['windows-latest', 'windows-x64'],
    ['ubuntu-24.04', 'linux-x64'],
  ])
    assert.match(release, new RegExp(`- runner: ${runner}\\n\\s+platform: ${platform}\\n`), runner)
  assert.doesNotMatch(release, /continue-on-error|GH_TOKEN|github\.token/)
  assert.match(
    step(release, 'Build the release payload'),
    /run: bun run desktop:electrobun:build:release\n?$/
  )
  const stage = step(release, 'Stage and inspect the release payload')
  assert.match(stage, /working-directory: apps\/desktop-electrobun/)
  assert.match(stage, /RELEASE_TAG="v\$\(jq -er \.version \.\.\/web\/package\.json\)"/)
  assert.match(stage, /bun run release:stage-build "\$PLATFORM" "\$RUNNER_TEMP\/staged"/)
  assert.match(stage, /bun run release:inspect "\$PLATFORM" "\$RUNNER_TEMP\/staged"/)
  assert.ok(
    release.indexOf('Build the release payload') < release.indexOf('Stage and inspect'),
    'build before staging'
  )
  assert.equal(
    rootPackage.scripts['desktop:electrobun:build:release'],
    'bun run --cwd apps/desktop-electrobun build:release'
  )
})

function requiresDesktop(paths) {
  const script = job('changes').split('        run: |\n')[1]
  const detector = script.slice(
    script.indexOf('          is_desktop_path()'),
    script.indexOf('          # Materialize the diff')
  )
  const result = spawnSync(
    'bash',
    [
      '-euo',
      'pipefail',
      '-c',
      `${detector}
for path in "$@"; do
  if is_desktop_path "$path"; then echo true; exit 0; fi
done
echo false`,
      'electrobun-input-test',
      ...paths,
    ],
    { encoding: 'utf8' }
  )
  assert.equal(result.status, 0, result.stderr)
  return result.stdout.trim() === 'true'
}

test('desktop change detection covers the shell, the bridge, the web seam and build inputs', () => {
  for (const path of [
    'apps/desktop-electrobun/src/bun/index.ts',
    'apps/desktop-electrobun/electrobun.config.ts',
    'apps/desktop-electrobun/scripts/smoke.ts',
    'apps/desktop/core/src/bridge.rs',
    'apps/desktop/core/Cargo.toml',
    'apps/desktop/core/Cargo.lock',
    'apps/web/src/desktopTransport.ts',
    'apps/web/src/api.ts',
    'apps/web/package.json',
    'bun.lock',
    'package.json',
    'rust-toolchain.toml',
    '.github/workflows/desktop.yml',
    'scripts/desktop-electrobun-workflow.test.mjs',
  ]) {
    assert.equal(requiresDesktop([path]), true, path)
  }
  for (const path of ['apps/web/src/desktopTransport.test.ts', 'docs/README.md']) {
    assert.equal(requiresDesktop([path]), false, path)
  }
})
