import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'bun:test'
import {
  admitExactPromotion,
  requireProtectedManualContext,
} from './stable-promotion-admission.mjs'
const sha = '4f753a192a43efeb680f5bedfbbd4c34e5dc1e27'
const repo = 'AndrewM-F/cortana'
const tag = { name: 'v0.95.15', protected: true, commit: { id: sha } }
const pipeline = {
  id: 3192986996,
  project_id: 88668306,
  source: 'api',
  tag: true,
  sha,
  ref: tag.name,
  status: 'success',
}
const publisher = {
  id: 18929696189,
  name: 'desktop-github-publish',
  status: 'success',
  tag: true,
  ref: tag.name,
  commit: { id: sha },
  pipeline,
}
const hosted = {
  id: 49163800735,
  event: 'workflow_dispatch',
  repository: { full_name: repo },
  head_repository: { full_name: repo },
  path: '.github/workflows/desktop-release.yml',
  head_sha: sha,
  run_attempt: 1,
  status: 'completed',
  conclusion: 'success',
}
const release = {
  id: 480840383,
  tag_name: tag.name,
  draft: false,
  prerelease: true,
  published_at: '2026-12-13T21:47:49Z',
  html_url: 'https://github.com/' + repo + '/releases/tag/' + tag.name,
  body: '<!-- cortana-hosted-unsigned-preview:' + sha + ':49163800735:1 -->',
}
const args = () =>
  structuredClone({
    request: {
      mode: 'owner-manual',
      tag: 'v0.95.15',
      sourceSha: sha,
      tagPipelineId: 3192986996,
      publisherJobId: 18929696189,
      hostedRunId: 49163800735,
    },
    tag,
    pipeline,
    publisher,
    hosted,
    release,
    githubTagSha: sha,
    mostRecentStable: 'v0.94.2',
    newerCandidates: [],
    now: Date.parse(release.published_at) + 10_000,
  })
test('matching provider records prove exact protected metadata staging lineage', () => {
  assert.deepEqual(admitExactPromotion(args()), {
    tag: 'v0.95.15',
    sourceSha: sha,
    workflowSha: sha,
    runId: '49163800735',
    runAttempt: 1,
  })
})
test('automatic soak is unchanged; manual only permits advancing the exact verified release', () => {
  let a = args()
  a.request.mode = 'automatic'
  assert.throws(() => admitExactPromotion(a), /soak/)
  a.now = Date.parse(release.published_at) + 96 * 60 * 60 * 1000
  assert.equal(admitExactPromotion(a).tag, 'v0.95.15')
  a = args()
  a.mostRecentStable = 'v0.95.16'
  assert.throws(() => admitExactPromotion(a), /downgrade/)
  a = args()
  a.newerCandidates.push('v0.95.16')
  assert.throws(() => admitExactPromotion(a), /newer/)
})
test('an explicit request cannot bypass exact provider lineage or require partial success', () => {
  for (const corrupt of [
    (a) => {
      a.tag.protected = false
    },
    (a) => {
      a.pipeline.status = 'failed'
    },
    (a) => {
      a.publisher.name = 'build'
    },
    (a) => {
      a.publisher.pipeline.project_id++
    },
    (a) => {
      a.hosted.run_attempt = 2
    },
    (a) => {
      a.hosted.conclusion = 'cancelled'
    },
    (a) => {
      a.githubTagSha = 'f'.repeat(40)
    },
    (a) => {
      a.now = Date.parse(release.published_at) - 1000
    },
    (a) => {
      a.release.body = 'no evidence'
    },
    (a) => {
      a.request.tag = 'v0.95.14'
    },
    (a) => {
      a.request.mode = 'arbitrary'
    },
  ]) {
    const a = args()
    corrupt(a)
    assert.throws(() => admitExactPromotion(a))
  }
})
test('fork, arbitrary pipeline, hold and mismatched checkout cannot stage', () => {
  const actual = {
    GITLAB_CI: 'true',
    CI_PROJECT_ID: '88668306',
    CI_JOB_NAME: 'desktop-github-stable-stage',
    CI_PIPELINE_SOURCE: 'push',
    CI_COMMIT_REF_PROTECTED: 'true',
    CI_DEFAULT_BRANCH: 'main',
    CI_COMMIT_BRANCH: 'main',
    CI_ENVIRONMENT_NAME: 'github-public-installers',
    CI_ENVIRONMENT_ACTION: 'prepare',
    CI_COMMIT_SHA: sha,
  }
  assert.doesNotThrow(() => requireProtectedManualContext(actual, sha))
  for (const patch of [
    { CI_PROJECT_ID: '999' },
    { CI_PIPELINE_SOURCE: 'merge_request_event' },
    { CI_PIPELINE_SOURCE: 'schedule' },
    { CI_COMMIT_REF_PROTECTED: 'false' },
    { STABLE_PROMOTION_HELD: 'true' },
    { CI_JOB_NAME: 'release' },
    { CI_COMMIT_SHA: 'f'.repeat(40) },
    { SHADOW_EXPECTED_SHA: sha },
    { CI_ENVIRONMENT_ACTION: 'start' },
  ])
    assert.throws(() => requireProtectedManualContext({ ...actual, ...patch }, sha))
})

test('only a manual protected main push exposes metadata staging', () => {
  const ci = readFileSync(new URL('../../.gitlab-ci.yml', import.meta.url), 'utf8')
  const stage = /^desktop-github-stable-stage:\n((?:[ \t]+[^\n]*\n)+)/m.exec(ci)?.[1]
  assert.ok(stage)
  assert.match(stage, /CI_PIPELINE_SOURCE == "push"/)
  assert.match(stage, /CI_COMMIT_REF_PROTECTED == "true"/)
  assert.match(stage, /CI_COMMIT_BRANCH == \$CI_DEFAULT_BRANCH/)
  assert.match(stage, /CI_COMMIT_TAG == null/)
  assert.equal((stage.match(/when: manual/g) ?? []).length, 1)
  assert.doesNotMatch(stage, /when: (?:always|on_success)/)
  assert.match(stage, /paths: \[stable-descriptor-stage\/\]/)
})
