import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const devBuildWorkflow = readFileSync(
  new URL('../.github/workflows/dev-build.yml', import.meta.url),
  'utf8'
)
const releaseAssetsWorkflow = readFileSync(
  new URL('../.github/workflows/release-assets.yml', import.meta.url),
  'utf8'
)
const desktopWorkflow = readFileSync(
  new URL('../.github/workflows/desktop.yml', import.meta.url),
  'utf8'
)
const versionGuardWorkflow = readFileSync(
  new URL('../.github/workflows/release-version-guard.yml', import.meta.url),
  'utf8'
)
const desktopConfigPath = fileURLToPath(
  new URL('../apps/desktop/src-tauri/tauri.conf.json', import.meta.url)
)
const desktopAppVersion = JSON.parse(readFileSync(desktopConfigPath, 'utf8')).version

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

test('rerunning a dev build republishes assets for its existing tag', () => {
  const cutDevRelease = job(devBuildWorkflow, 'cut-dev-release')

  assert.match(cutDevRelease, /if gh release view "\$tag" --repo "\$repo"/)
  assert.match(cutDevRelease, /already exists; retrying asset publication/)
  assert.match(cutDevRelease, /gh release create "\$tag"[\s\S]*?--prerelease --target "\$SHA"/)
  assert.match(cutDevRelease, /gh release view "\$tag" --repo "\$repo" --json isPrerelease/)
  assert.match(
    cutDevRelease,
    /gh workflow run release-assets\.yml[\s\S]*?-f tag="\$tag" -f version_override="\$version"/
  )
  assert.doesNotMatch(cutDevRelease, /already exists; nothing to do/)
})

test('dev release versions use the checked-out desktop source version', () => {
  const cutDevRelease = job(devBuildWorkflow, 'cut-dev-release')
  const checkout = cutDevRelease.indexOf('name: Check out the source version')
  const publish = cutDevRelease.indexOf('name: Publish the dev pre-release and start the build')

  assert.notEqual(checkout, -1)
  assert.ok(publish > checkout)
  assert.match(cutDevRelease, /ref: \$\{\{ github\.sha \}\}/)
  assert.ok(cutDevRelease.includes('apps/desktop/src-tauri/tauri.conf.json'))
  assert.match(cutDevRelease, /version="\$\{base\}-dev\.\$\{RUN_NUMBER\}"/)
  assert.doesNotMatch(cutDevRelease, /repos\/\$repo\/releases\/latest/)
  assert.doesNotMatch(cutDevRelease, /cat .*tauri\.conf\.json/)

  const versionAssignment = cutDevRelease.match(
    /base="\$\(\s*jq -er '([\s\S]*?)'\s+apps\/desktop\/src-tauri\/tauri\.conf\.json\s*\)"/
  )
  assert.ok(versionAssignment, 'dev base must be extracted from the desktop app config')
  const versionFilter = versionAssignment[1]
  const fromFixture = (version) =>
    execFileSync('jq', ['-er', versionFilter], {
      input: JSON.stringify({ version }),
      encoding: 'utf8',
    }).trim()

  assert.equal(fromFixture('0.66.1'), '0.66.1')
  assert.equal(fromFixture('0.80.0'), '0.80.0')
  for (const invalidVersion of ['0.66.1-dev.7', 'not-semver', '0.0.0']) {
    assert.throws(() => fromFixture(invalidVersion))
  }
  assert.throws(() => fromFixture(17))

  const extractedVersion = execFileSync('jq', ['-er', versionFilter, desktopConfigPath], {
    encoding: 'utf8',
  }).trim()
  assert.equal(extractedVersion, desktopAppVersion)
  assert.match(desktopAppVersion, /^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$/)
  assert.notEqual(desktopAppVersion, '0.0.0')
  assert.match(`v${desktopAppVersion}-dev.17`, /^v[0-9]+\.[0-9]+\.[0-9]+-dev\.17$/)
})

test('latest.json is verified against ready assets before publication', () => {
  const manifest = job(releaseAssetsWorkflow, 'manifest')
  const macosTrust = job(releaseAssetsWorkflow, 'macos_trust')
  const verify = job(releaseAssetsWorkflow, 'verify')

  assert.match(manifest, /needs: \[prepare, binaries, desktop, macos_trust\]/)
  assert.match(manifest, /needs\.binaries\.result == 'success'/)
  assert.match(manifest, /needs\.desktop\.result == 'success'/)
  assert.match(manifest, /needs\.macos_trust\.result == 'success'/)
  const generate = manifest.indexOf('name: Generate merged updater manifest')
  const strictCandidateCheck = manifest.indexOf(
    'name: Verify published assets and candidate updater manifest'
  )
  const upload = manifest.indexOf('name: Upload merged updater manifest')
  assert.ok(generate >= 0 && strictCandidateCheck > generate && upload > strictCandidateCheck)
  assert.match(manifest, /CORTANA_REQUIRE_MINISIGN: '1'/)
  assert.match(
    manifest,
    /verify-desktop-release\.sh "\$RELEASE_TAG"\s+--manifest-candidate "\$RUNNER_TEMP\/latest\.json"/
  )
  assert.doesNotMatch(manifest, /--allow-partial/)
  assert.match(verify, /needs: \[prepare, binaries, desktop, manifest, macos_trust\]/)
  assert.match(verify, /scripts\/verify-desktop-release\.sh "\$RELEASE_TAG"/)
  assert.doesNotMatch(verify, /--manifest-candidate/)
  assert.match(macosTrust, /needs: \[prepare, binaries, desktop\]/)
  assert.doesNotMatch(macosTrust, /needs: \[binaries, desktop, manifest\]/)
})

test('the generic release updater can advance both Bun workspace versions', () => {
  const config = JSON.parse(
    readFileSync(new URL('../release-please-config.json', import.meta.url), 'utf8')
  )
  assert.ok(
    config['extra-files'].some((entry) => entry.path === 'bun.lock' && entry.type === 'generic')
  )
  const lock = readFileSync(new URL('../bun.lock', import.meta.url), 'utf8')
  for (const workspace of ['apps/web', 'apps/desktop']) {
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

test('daily and dev producers serialize retries without deleting history', () => {
  const daily = readFileSync(
    new URL('../.github/workflows/daily-release.yml', import.meta.url),
    'utf8'
  )
  const promote = readFileSync(
    new URL('../.github/workflows/desktop-promote-stable.yml', import.meta.url),
    'utf8'
  )
  assert.match(daily, /cron: '33 12 \* \* \*'/)
  assert.match(daily, /release-policy\.py daily/)
  assert.match(promote, /release-policy\.py promote/)
  assert.doesNotMatch(promote, /force:|version:/)
  assert.match(devBuildWorkflow, /cancel-in-progress: false/)
  assert.doesNotMatch(devBuildWorkflow, /gh release delete|cleanup-tag|Prune old|head_commit/)
  assert.match(releaseAssetsWorkflow, /group: release-assets-\$\{\{ inputs\.tag \}\}/)
  assert.match(releaseAssetsWorkflow, /release-policy\.py inspect/)
  assert.match(releaseAssetsWorkflow, /release-policy\.py qualify/)
  assert.doesNotMatch(releaseAssetsWorkflow, /types: \[published\]/)
  assert.doesNotMatch(releaseAssetsWorkflow, /always\(\)/)
})

test('source version automation defers publication to the daily asset producer', () => {
  const source = readFileSync(new URL('../.github/workflows/release.yml', import.meta.url), 'utf8')
  assert.match(source, /defer-publication: true/)
  assert.match(source, /prerelease: true/)
  const config = readFileSync(new URL('../.github/code-foundry.yml', import.meta.url), 'utf8')
  assert.doesNotMatch(config, /^release_batching_soak_hours:/m)
  assert.doesNotMatch(config, /^release_batching_qualification_workflow:/m)
})

test('the real matrix producer builds only macOS for dev and all desktops for daily', () => {
  const block = releaseAssetsWorkflow.match(
    /python3 - <<'PYMATRIX'\n([\s\S]*?)\n          PYMATRIX/
  )
  assert.ok(block)
  const source = block[1]
    .split('\n')
    .map((line) => line.slice(10))
    .join('\n')
  for (const [tag, desktopCount, binaryCount] of [
    ['v0.70.4-dev.7', 1, 1],
    ['v0.70.4-daily.20752', 3, 2],
  ]) {
    const script = source.replace(
      /with open\(os.environ\['GITHUB_OUTPUT'\], 'a'\) as output:[\s\S]*/,
      'print(json.dumps(dict(binaries=binaries, desktop=desktop)))'
    )
    const matrix = JSON.parse(
      execFileSync('python3', ['-c', script], {
        env: { ...process.env, RELEASE_TAG: tag },
        encoding: 'utf8',
      })
    )
    assert.equal(matrix.desktop.length, desktopCount)
    assert.equal(matrix.binaries.length, binaryCount)
    assert.equal(matrix.desktop[0].runner, 'macos-14')
    assert.ok(matrix.binaries.every((entry) => !entry.target.includes('windows')))
  }
})

test('qualification uses pinned tooling and immutable per-attempt evidence', () => {
  const promotion = readFileSync(
    new URL('../.github/workflows/desktop-promote-stable.yml', import.meta.url),
    'utf8'
  )
  assert.doesNotMatch(releaseAssetsWorkflow, /ref: main/)
  assert.doesNotMatch(promotion, /ref: main/)
  assert.match(releaseAssetsWorkflow, /ref: \$\{\{ github.sha \}\}/)
  assert.match(releaseAssetsWorkflow, /path: \.release-tooling/)
  assert.match(releaseAssetsWorkflow, /\.release-tooling\/scripts\/apply-dev-version.py/)
  assert.match(releaseAssetsWorkflow, /\.release-tooling\/scripts\/verify-release.sh/)
  const verify = job(releaseAssetsWorkflow, 'verify')
  const before = verify.indexOf('release-policy.py snapshot')
  const strict = verify.indexOf('scripts/verify-desktop-release.sh')
  const receipt = verify.indexOf('release-policy.py qualify')
  const immutable = verify.lastIndexOf('uses: actions/upload-artifact@')
  assert.ok(before >= 0 && before < strict && strict < receipt && receipt < immutable)
  assert.match(
    verify,
    /release-qualification-\$\{\{ github.run_id \}\}-\$\{\{ github.run_attempt \}\}/
  )
  assert.match(verify, /overwrite: false/)
})

test('verification-only recovery skips every payload writer and retains trust gates', () => {
  assert.match(
    job(releaseAssetsWorkflow, 'prepare'),
    /verify_only: \$\{\{ steps.inspect.outputs.verify_only \}\}/
  )
  for (const id of ['binaries', 'desktop']) {
    assert.match(job(releaseAssetsWorkflow, id), /if: needs.prepare.outputs.build == 'true'/)
  }
  assert.doesNotMatch(job(releaseAssetsWorkflow, 'manifest'), /verify_only/)
  const verify = job(releaseAssetsWorkflow, 'verify')
  assert.match(verify, /needs.macos_trust.result == 'success'/)
  for (const id of ['binaries', 'desktop', 'manifest']) {
    assert.ok(verify.includes(`needs.${id}.result == 'skipped'`))
    assert.ok(verify.includes(`needs.${id}.result == 'success'`))
  }
  assert.match(verify, /VERIFY_ONLY: \$\{\{ needs.prepare.outputs.verify_only \}\}/)
  const snapshot = verify.indexOf('release-assets-${{ github.run_id }}-${{ github.run_attempt }}')
  const strict = verify.indexOf('scripts/verify-desktop-release.sh')
  assert.ok(snapshot >= 0 && snapshot < strict)
  assert.match(verify, /CORTANA_REQUIRE_MINISIGN: '1'/)
})

test('verification recovery keeps workflow Actions read while limiting write scope', () => {
  const verify = job(releaseAssetsWorkflow, 'verify')
  const permissions = verify.match(/    permissions:\n([\s\S]*?)    env:/)
  assert.ok(permissions)
  assert.match(permissions[1], /contents: write/)
  assert.match(permissions[1], /actions: read/)
  assert.doesNotMatch(permissions[1], /actions: write|id-token:|security-events:|pull-requests:/)
})
test('ad-hoc macOS bundling exposes subprocess failure diagnostics', () => {
  const recovery = releaseAssetsWorkflow
    .split('      - name: Build and sign desktop (macOS ad-hoc recovery)')[1]
    .split('      - name: Build and sign desktop (Linux and Windows)')[0]
  assert.ok(recovery.includes('args: ${{ matrix.args }} --verbose'))
  assert.ok(recovery.includes("APPLE_SIGNING_IDENTITY: '-'"))
  assert.ok(releaseAssetsWorkflow.includes('- name: Verify macOS trust and stapling'))
})

test('both privileged builders pin and recheck the planned source before execution', () => {
  const prepare = job(releaseAssetsWorkflow, 'prepare')
  assert.ok(prepare.includes('source_sha: ${{ steps.inspect.outputs.source_sha }}'))
  for (const id of ['binaries', 'desktop']) {
    const builder = job(releaseAssetsWorkflow, id)
    const checkout = builder.indexOf('ref: ${{ needs.prepare.outputs.source_sha }}')
    const check = builder.indexOf('release-policy.py verify-source')
    const execute = builder.indexOf('Apply the dev version override')
    assert.ok(checkout >= 0 && checkout < check && check < execute)
    assert.ok(!builder.includes('ref: ${{ env.RELEASE_TAG }}'))
  }
})

test('publishing jobs recheck source and Tauri build cannot upload directly', () => {
  const desktop = job(releaseAssetsWorkflow, 'desktop')
  assert.doesNotMatch(desktop, /tagName:|releaseId:/)
  assert.match(desktop, /release-policy.py publish-desktop/)
  assert.match(job(releaseAssetsWorkflow, 'binaries'), /release-policy.py publish cortana-/)
  const manifest = job(releaseAssetsWorkflow, 'manifest')
  assert.match(manifest, /SOURCE_SHA: \$\{\{ needs.prepare.outputs.source_sha \}\}/)
  assert.match(manifest, /release-policy.py publish "\$RUNNER_TEMP\/latest.json"/)
})
