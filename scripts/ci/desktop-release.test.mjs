import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const path = (file) => fileURLToPath(new URL(`../../${file}`, import.meta.url))
const read = (file) => readFileSync(path(file), 'utf8')

// GitLab resolves `extends` before it reads a job; the lint API checks the merged result, so these
// assertions read the same merged shape instead of keys a job only inherits.
const mergedJob = (ci, name, seen = []) => {
  const job = ci[name]
  if (!job && name.startsWith('.')) return {}
  assert.ok(job, `no job ${name}`)
  assert.ok(!seen.includes(name), `extends cycle: ${[...seen, name].join(' -> ')}`)
  const parents = job.extends === undefined ? [] : [job.extends].flat()
  const inherited = Object.assign(
    {},
    ...parents.map((parent) => mergedJob(ci, parent, [...seen, name]))
  )
  return { ...inherited, ...job }
}

test('GitLab legacy tagged jobs refuse the GitHub preview before considering tag rules', () => {
  const ci = Bun.YAML.parse(read('.gitlab-ci.yml'))
  for (const name of [
    'desktop-prepare-mlx:macos',
    'desktop-daily:macos-arm64',
    'desktop-daily-linux',
    'desktop-stable',
  ]) {
    const job = mergedJob(ci, name)
    assert.equal(job.resource_group, 'cortana-desktop-release', name)
    // The Mac jobs take their runner from the shared macOS template; the Linux ones name the tier.
    if (name.includes('macos')) assert.ok(job.extends.includes('.adea-macos'), name)
    else assert.equal(job.tags[0], 'linux-x64', name)
    assert.deepEqual(
      job.rules[0],
      { if: '$DESKTOP_GITHUB_UNSIGNED_PREVIEW == "1"', when: 'never' },
      name
    )
    assert.ok(
      job.rules.some((rule) => rule.if === '$CI_COMMIT_TAG =~ /^v[0-9]+\\.[0-9]+\\.[0-9]+$/'),
      name
    )
  }
  // The stable promotion waits for the daily but runs whatever it did, so a broken build never
  // holds back a promotion that is already qualified.
  const stable = mergedJob(ci, 'desktop-stable')
  assert.deepEqual(stable.needs, [
    { job: 'desktop-daily-linux', artifacts: false, optional: true },
    { job: 'desktop-daily-windows', artifacts: false, optional: true },
  ])
  assert.deepEqual(stable.rules.slice(1), [
    { if: '$CI_COMMIT_TAG =~ /^v[0-9]+\\.[0-9]+\\.[0-9]+$/', when: 'always' },
    { when: 'never' },
  ])
  assert.match(ci['desktop-daily-linux'].script.join('\n'), /adea-desktop-release daily/)
  assert.match(stable.script.join('\n'), /adea-desktop-release stable/)

  // The macOS half compiles MLX in its own credential-free job and carries the sealed workspace
  // into the daily at the one path scripts/release/mlx-handoff.mjs accepts.
  const prepare = mergedJob(ci, 'desktop-prepare-mlx:macos')
  assert.match(prepare.script.join('\n'), /scripts\/release\/prepare-mlx-release-workspace\.sh/)
  assert.deepEqual(prepare.artifacts.paths, ['cortana-mlx-export/'])
  assert.equal(prepare.artifacts.reports.dotenv, 'cortana-mlx-export/producer.env')
  assert.match(prepare.script.join('\n'), /CORTANA_MLX_PREPARE_JOB_ID.*CI_JOB_ID/)
  assert.ok(prepare.extends.includes('.adea-macos'))
  const mac = mergedJob(ci, 'desktop-daily:macos-arm64')
  assert.deepEqual(mac.needs, [{ job: 'desktop-prepare-mlx:macos', artifacts: true }])
  assert.equal(mac.variables.CORTANA_MLX_STAGE_WORKSPACE, '/tmp/cortana-mlx-input/cortana-mlx')
  const macSteps = mac.script.join('\n')
  assert.match(
    macSteps,
    /mlx-handoff\.mjs verify[\s\S]*mv "\$handoff\/cortana-mlx" "\$CORTANA_MLX_STAGE_WORKSPACE"[\s\S]*rmdir "\$handoff"[\s\S]*adea-desktop-release daily/
  )
  assert.doesNotMatch(macSteps, /--allow-dirty|--skip-clean/)
  // The Linux half runs after macOS whatever its outcome.
  assert.deepEqual(mergedJob(ci, 'desktop-daily-linux').needs, [
    { job: 'desktop-daily:macos-arm64', artifacts: false, optional: true },
  ])
  // The Windows half runs on the Windows build host after Linux, through a thin wrapper that keeps
  // the release logic in scripts and keeps the receipt as a job artifact.
  const windows = mergedJob(ci, 'desktop-daily-windows')
  assert.equal(windows.resource_group, 'cortana-desktop-release')
  assert.deepEqual(windows.tags, ['adea-windows', 'exec-shell'])
  assert.deepEqual(windows.rules[0], {
    if: '$DESKTOP_GITHUB_UNSIGNED_PREVIEW == "1"',
    when: 'never',
  })
  assert.ok(
    windows.rules.some((rule) => rule.if === '$CI_COMMIT_TAG =~ /^v[0-9]+\\.[0-9]+\\.[0-9]+$/')
  )
  assert.deepEqual(windows.needs, [
    { job: 'desktop-daily-linux', artifacts: false, optional: true },
  ])
  assert.match(windows.script.join('\n'), /scripts\\desktop\\desktop-release-windows\.ps1/)
  assert.deepEqual(windows.artifacts.paths, ['desktop-release-receipts/'])
  const wrapper = read('scripts/desktop/desktop-release-windows.ps1')
  assert.match(wrapper, /ADEA_APP_RENDERER = 'cef'/)
  assert.match(wrapper, /ci\/desktop-release\.sh" daily/)
})

test('Cortana MR and train jobs disable test suites and retain Desktop static checks', () => {
  const ci = Bun.YAML.parse(read('.gitlab-ci.yml'))
  // The suites run in a fleet qualification run only (SHADOW_EXPECTED_SHA set); every other
  // pipeline stops at the `never` that follows.
  // hardware-linux-x64 stays paused in every pipeline until its runner has an amd64 base image.
  assert.deepEqual(ci['hardware-linux-x64'].rules[0], { when: 'never' })
  for (const name of ['unit', 'rust-test', 'desktop-core-test']) {
    // It waits for no other job, so a failed check elsewhere in the run does not skip it.
    assert.deepEqual(ci[name].rules[0], { if: '$SHADOW_EXPECTED_SHA', needs: [] }, name)
    assert.deepEqual(ci[name].rules[1], { when: 'never' }, name)
    assert.equal(ci[name].artifacts.reports.junit, 'junit-reports/*.xml', name)
  }
  const desktop = ci['desktop-core-static']
  assert.equal(desktop.stage, 'static')
  assert.match(desktop.script.join('\n'), /cargo fmt/)
  assert.match(desktop.script.join('\n'), /cargo clippy/)
  assert.doesNotMatch(desktop.script.join('\n'), /cargo test|bun test|pytest|smoke/)
  // Includes are grouped by pinned ref, so security.yml need not be in the first entry.
  assert.ok(ci.include.some((entry) => [entry.file].flat().includes('templates/security.yml')))
})

test('only the hosted dispatch and publisher use the scoped GitLab environment', () => {
  const ci = Bun.YAML.parse(read('.gitlab-ci.yml'))
  for (const name of ['desktop-github-dispatch', 'desktop-github-publish'])
    assert.deepEqual(ci[name].environment, { name: 'github-public-installers', action: 'prepare' })
  assert.equal(ci['desktop-github-release-admission'].environment, undefined)
})

test('verification runs on the merge train and pre-train admission performs no checks', () => {
  const ci = Bun.YAML.parse(read('.gitlab-ci.yml'))
  assert.deepEqual(ci.workflow.rules, [
    // Only the protected GitLab API may admit an explicitly armed GitHub preview tag.
    // The next rule rejects every other tag before the general API/web/schedule rules.
    {
      if:
        '$CI_COMMIT_TAG && $CI_PIPELINE_SOURCE == "api" && $CI_COMMIT_REF_PROTECTED == "true" && ' +
        '$DESKTOP_GITHUB_RELEASE_ENABLED == "1" && $DESKTOP_GITHUB_UNSIGNED_PREVIEW == "1"',
      auto_cancel: { on_new_commit: 'none', on_job_failure: 'none' },
    },
    { if: '$CI_COMMIT_TAG', when: 'never' },
    { if: '$SHADOW_EXPECTED_SHA && $CI_COMMIT_SHA != $SHADOW_EXPECTED_SHA', when: 'never' },
    {
      if: '$SHADOW_EXPECTED_SHA && ($CI_PIPELINE_SOURCE == "pipeline" || $CI_PIPELINE_SOURCE == "api")',
      auto_cancel: { on_new_commit: 'none', on_job_failure: 'none' },
    },
    { if: '$CI_PIPELINE_SOURCE == "schedule"' },
    { if: '$CI_PIPELINE_SOURCE == "web"' },
    // A later push must not cancel the protected release run the fleet follow-up starts.
    { if: '$CI_PIPELINE_SOURCE == "api"', auto_cancel: { on_new_commit: 'none' } },
    {
      if: '$CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH',
      auto_cancel: { on_new_commit: 'none', on_job_failure: 'none' },
    },
    { if: '$CI_PIPELINE_SOURCE == "merge_request_event"' },
    { when: 'never' },
  ])
  // The template revision is pinned by commit, and every job that sets its own script or
  // before_script starts with the qualification guard.
  assert.match(ci.include[0].ref, /^[0-9a-f]{40}$/)
  const guard = ['.adea-qualification-guard', 'script']
  for (const name of ['mr-admission', 'release-consistency-guard'])
    assert.deepEqual(ci[name].script[0], guard, name)
  for (const name of ['desktop-core-static', 'desktop-core-test', 'hardware-linux-x64'])
    assert.deepEqual(ci[name].before_script[0], guard, name)
  // Ordinary non-draft merge requests keep their required static checks; every other
  // non-train pipeline skips them.
  const skipOutsideOrdinaryMergeRequest =
    '$CI_PIPELINE_SOURCE == "merge_request_event" && $CI_MERGE_REQUEST_EVENT_TYPE != "merge_train" && ($CI_MERGE_REQUEST_EVENT_TYPE != "detached" || $CI_MERGE_REQUEST_SOURCE_PROJECT_ID != $CI_PROJECT_ID || $CI_MERGE_REQUEST_PROJECT_ID != $CI_PROJECT_ID || $CI_MERGE_REQUEST_TARGET_BRANCH_NAME != $CI_DEFAULT_BRANCH || $CI_MERGE_REQUEST_DRAFT == "true")'
  for (const name of [
    'static',
    'build',
    'rust-format',
    'rust-lint',
    'python-lint',
    'desktop-core-static',
  ])
    assert.deepEqual(
      ci[name].rules[0],
      { if: skipOutsideOrdinaryMergeRequest, when: 'never' },
      name
    )
  for (const name of [
    'static',
    'build',
    'rust-format',
    'rust-lint',
    'python-lint',
    'desktop-core-static',
  ])
    assert.deepEqual(ci[name].rules[1], ['.adea-rules', 'not-draft'], name)
  const verificationRule =
    '$CI_PIPELINE_SOURCE == "merge_request_event" && ($CI_MERGE_REQUEST_EVENT_TYPE == "merge_train" || ($CI_MERGE_REQUEST_EVENT_TYPE == "detached" && $CI_MERGE_REQUEST_SOURCE_PROJECT_ID == $CI_PROJECT_ID && $CI_MERGE_REQUEST_PROJECT_ID == $CI_PROJECT_ID && $CI_MERGE_REQUEST_TARGET_BRANCH_NAME == $CI_DEFAULT_BRANCH && $CI_MERGE_REQUEST_DRAFT != "true"))'
  for (const name of ['secret-scan', 'semgrep', 'dependency-audit', 'commit-identity'])
    assert.ok(
      ci[name].rules.some((rule) => rule.if === verificationRule),
      name
    )
  for (const name of ['secret-scan', 'semgrep', 'dependency-audit', 'commit-identity'])
    assert.deepEqual(ci[name].rules[0], ['.adea-rules', 'not-draft'], name)
  assert.equal(ci['release-mr'].allow_failure, false)
  assert.deepEqual(ci['release-mr'].rules, [
    ['.adea-rules', 'not-draft'],
    {
      if: '$CI_PIPELINE_SOURCE == "merge_request_event" && $CI_MERGE_REQUEST_EVENT_TYPE == "detached" && $CI_MERGE_REQUEST_SOURCE_PROJECT_ID == $CI_PROJECT_ID && $CI_MERGE_REQUEST_PROJECT_ID == $CI_PROJECT_ID && $CI_MERGE_REQUEST_TARGET_BRANCH_NAME == $CI_DEFAULT_BRANCH && $CI_MERGE_REQUEST_DRAFT != "true" && $CI_MERGE_REQUEST_SOURCE_BRANCH_NAME =~ /^release-please--/',
    },
  ])
  assert.match(ci['release-consistency-guard'].rules.at(-1).if, /merge_train/)
  const admission = ci['mr-admission']
  assert.equal(admission.variables.GIT_STRATEGY, 'none')
  assert.deepEqual(admission.before_script, [])
  assert.deepEqual(admission.after_script, [])
  // The qualification guard, then the one line the job prints.
  assert.equal(admission.script.length, 2)
  assert.match(admission.script[1], /^echo .*no code verification was performed/)
  assert.equal(admission.rules.filter((rule) => rule.if?.includes('merge_train')).length, 0)
})
