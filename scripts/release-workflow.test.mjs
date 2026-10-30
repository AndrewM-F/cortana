import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'

const read = (path) => readFileSync(new URL(`../${path}`, import.meta.url), 'utf8')
const desktopWorkflow = read('.github/workflows/desktop.yml')
const versionGuardWorkflow = read('.github/workflows/release-version-guard.yml')
const releaseConfig = JSON.parse(read('apps/desktop-electrobun/release-config.json'))
const callers = {
  control: '.github/workflows/desktop-release-control.yml',
  assets: '.github/workflows/desktop-release-assets.yml',
  finalize: '.github/workflows/desktop-release-finalize.yml',
}
const caller = Object.fromEntries(Object.entries(callers).map(([id, path]) => [id, read(path)]))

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

test('release-config names the desktop release callers', () => {
  assert.deepEqual(releaseConfig.releaseWorkflows, {
    control: callers.control,
    assets: callers.assets,
  })
  assert.match(caller.control, /^name: Desktop release control$/m)
  assert.match(caller.assets, /^name: Desktop release assets$/m)
})

test('callers pin the framework reusable workflows to the release the packages install', () => {
  // adea-update-app-framework moves the tarball and these pins together; a half-done
  // update leaves a commit labelled with another version, or two commits.
  const version = /app-framework-(\d+\.\d+\.\d+)\.tgz/.exec(read('apps/web/package.json'))?.[1]
  assert.ok(version, 'apps/web installs an app-framework release tarball')
  const pins = new Set()
  for (const [id, source] of Object.entries(caller)) {
    const uses = [...source.matchAll(/^\s+uses: (.+)$/gm)].map((match) => match[1])
    assert.ok(uses.length > 0, `${id} calls no reusable workflow`)
    for (const reference of uses) {
      const pinned =
        /^adea-ai\/app-framework\/\.github\/workflows\/desktop-release-(control|assets|finalize)\.yml@([0-9a-f]{40}) # v(\S+)$/.exec(
          reference
        )
      assert.ok(pinned, reference)
      assert.equal(pinned[1], id, `${id} calls ${reference}`)
      assert.equal(
        pinned[3],
        version,
        `${id} pins v${pinned[3]} but the packages install v${version}`
      )
      pins.add(pinned[2])
    }
  }
  assert.equal(pins.size, 1, 'every caller pins the same framework commit')
})

test('callers never inherit secrets and map the signing key explicitly', () => {
  for (const [id, source] of Object.entries(caller)) {
    assert.doesNotMatch(source, /secrets: inherit/, id)
    assert.match(source, /^permissions: \{\}$/m, id)
  }
  const secrets = [...caller.assets.matchAll(/\$\{\{ secrets\.([A-Z0-9_]+) \}\}/g)].map((m) => m[1])
  assert.deepEqual(secrets, ['DESKTOP_UPDATE_SIGNING_KEY'])
  assert.match(
    caller.assets,
    /    secrets:\n      ADEA_RELEASE_SIGNING_KEY: \$\{\{ secrets\.DESKTOP_UPDATE_SIGNING_KEY \}\}\n/
  )
  for (const id of ['control', 'finalize']) assert.doesNotMatch(caller[id], /secrets\./, id)
  const keyId = /release-signing-key-id: (\S+)/.exec(caller.assets)?.[1]
  assert.ok(keyId && keyId in releaseConfig.releaseSigningKeys, 'signing key id is trusted')
})

test('the assets caller keeps the dispatch shape the framework verifies', () => {
  const assets = caller.assets
  assert.match(assets, /^run-name: framework-release-assets:\$\{\{ inputs\.tag \}\}$/m)
  assert.match(assets, /^on:\n  workflow_dispatch:\n    inputs:\n      tag:\n/m)
  assert.doesNotMatch(assets, /^  (push|schedule|pull_request|workflow_run):/m)
  const call = job(assets, 'assets')
  assert.match(call, /app-directory: apps\/desktop-electrobun\n/)
  assert.match(call, /platforms: '\["macos-arm64","windows-x64","linux-x64"\]'/)
  assert.match(call, /renderer: native\n/)
  assert.match(call, /prepare-command: rustup toolchain install\n/)
  assert.match(call, /permissions:\n      contents: write\n      actions: read\n/)
})

test('the control caller cuts dev on push, daily then stable on schedule, behind the billing pause', () => {
  const control = caller.control
  assert.match(control, /^  push:\n    branches: \[main\]$/m)
  assert.match(control, /^  schedule:\n    - cron: /m)
  assert.match(control, /options: \[dev, daily, promote\]/)
  assert.match(control, /cancel-in-progress: false/)
  for (const [id, channel] of [
    ['dev', 'dev'],
    ['daily', 'daily'],
    ['stable', 'stable'],
  ]) {
    const call = job(control, id)
    assert.match(call, /vars\.CI_BILLING_PAUSED != 'true'/, id)
    assert.match(call, new RegExp(`channel: ${channel}\\n`), id)
    assert.match(call, /app-directory: apps\/desktop-electrobun\n/, id)
  }
  assert.match(job(control, 'dev'), /github\.event_name == 'push'/)
  assert.match(job(control, 'daily'), /github\.event_name == 'schedule'/)
  const stable = job(control, 'stable')
  assert.match(stable, /needs: daily\n/)
  assert.match(stable, /needs\.daily\.result == 'success'/)
  assert.match(stable, /stable-promotion-held: \$\{\{ vars\.STABLE_PROMOTION_HELD == 'true' \}\}/)
})

test('finalize follows successful main daily assets runs and skips dev tags', () => {
  const finalize = caller.finalize
  assert.match(
    finalize,
    /workflow_run:\n    workflows: \[Desktop release assets\]\n    types: \[completed\]/
  )
  const gate = job(finalize, 'finalize')
  assert.match(gate, /github\.event\.workflow_run\.conclusion == 'success'/)
  assert.match(gate, /github\.event\.workflow_run\.event == 'workflow_dispatch'/)
  assert.match(gate, /github\.event\.workflow_run\.head_branch == 'main'/)
  assert.match(gate, /!contains\(github\.event\.workflow_run\.display_title, '-dev\.'\)/)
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

test('source version automation defers publication to desktop release finalization', () => {
  const source = readFileSync(new URL('../.github/workflows/release.yml', import.meta.url), 'utf8')
  assert.match(source, /defer-publication: true/)
  assert.match(source, /prerelease: true/)
  const config = readFileSync(new URL('../.github/code-foundry.yml', import.meta.url), 'utf8')
  assert.doesNotMatch(config, /^release_batching_soak_hours:/m)
  assert.doesNotMatch(config, /^release_batching_qualification_workflow:/m)
})
