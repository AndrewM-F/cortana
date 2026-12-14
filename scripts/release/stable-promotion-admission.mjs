const repository = 'AndrewM-F/cortana'
const projectId = 88668306
const semver = /^v(0|[1-9][0-9]{0,9})\.(0|[1-9][0-9]{0,9})\.(0|[1-9][0-9]{0,9})$/
const commit = /^[a-f0-9]{40}$/
const id = (n) => Number.isSafeInteger(n) && n > 0
const require = (ok, reason) => {
  if (!ok) throw new Error(reason)
}

function compareVersion(a, b) {
  const aParts = semver.exec(a).slice(1).map(Number)
  const bParts = semver.exec(b).slice(1).map(Number)
  return aParts.findIndex((part, i) => part !== bParts[i]) === -1
    ? 0
    : aParts.map((part, i) => part - bParts[i]).find((delta) => delta !== 0)
}

export function requireProtectedManualContext(env, checkout) {
  require(env.GITLAB_CI === 'true' &&
    env.CI_PROJECT_ID === String(projectId) &&
    env.CI_JOB_NAME === 'desktop-github-stable-stage' &&
    env.CI_PIPELINE_SOURCE === 'push' &&
    env.CI_COMMIT_REF_PROTECTED === 'true' &&
    env.CI_DEFAULT_BRANCH === 'main' &&
    env.CI_COMMIT_BRANCH === 'main' &&
    env.CI_ENVIRONMENT_NAME === 'github-public-installers' &&
    env.CI_ENVIRONMENT_ACTION === 'prepare' &&
    !env.CI_COMMIT_TAG &&
    !env.ADEA_QUALIFICATION &&
    !env.SHADOW_EXPECTED_SHA &&
    !env.DESKTOP_RELEASE_DRY_RUN &&
    commit.test(env.CI_COMMIT_SHA ?? '') &&
    env.CI_COMMIT_SHA === checkout &&
    env.STABLE_PROMOTION_HELD !== 'true', 'Requires an unheld protected Cortana Stable staging job')
}

/** The caller reads these objects from the named providers; inputs alone never attest a release. */
export function admitExactPromotion({
  request,
  tag,
  pipeline,
  publisher,
  hosted,
  release,
  githubTagSha,
  mostRecentStable,
  newerCandidates,
  now,
}) {
  const { mode, tag: requested, sourceSha, tagPipelineId, publisherJobId, hostedRunId } = request
  require(['owner-manual', 'automatic'].includes(mode) &&
    semver.test(requested) &&
    commit.test(sourceSha) &&
    id(tagPipelineId) &&
    id(publisherJobId) &&
    id(hostedRunId) &&
    Number.isSafeInteger(now), 'Invalid exact promotion request')
  require(tag?.name === requested &&
    tag.protected === true &&
    tag.commit?.id === sourceSha &&
    githubTagSha === sourceSha, 'GitLab and GitHub did not attest the same protected tag')
  require(pipeline?.id === tagPipelineId &&
    pipeline.project_id === projectId &&
    pipeline.source === 'api' &&
    pipeline.tag === true &&
    pipeline.sha === sourceSha &&
    pipeline.ref === requested &&
    pipeline.status === 'success' &&
    publisher?.id === publisherJobId &&
    publisher.name === 'desktop-github-publish' &&
    publisher.status === 'success' &&
    publisher.tag === true &&
    publisher.ref === requested &&
    publisher.commit?.id === sourceSha &&
    publisher.pipeline?.project_id === projectId &&
    publisher.pipeline.id === tagPipelineId &&
    publisher.pipeline.sha === sourceSha &&
    publisher.pipeline.ref === requested &&
    publisher.pipeline.source === 'api', 'The exact protected GitLab publisher did not pass')
  require(hosted?.id === hostedRunId &&
    hosted.event === 'workflow_dispatch' &&
    hosted.repository?.full_name === repository &&
    hosted.head_repository?.full_name === repository &&
    hosted.path === '.github/workflows/desktop-release.yml' &&
    hosted.head_sha === sourceSha &&
    hosted.run_attempt === 1 &&
    hosted.status === 'completed' &&
    hosted.conclusion === 'success', 'The exact original hosted workflow did not pass')
  const marker = '<!-- cortana-hosted-unsigned-preview:' + sourceSha + ':' + hostedRunId + ':1 -->'
  const published = Date.parse(release?.published_at)
  require(release?.tag_name === requested &&
    id(release.id) &&
    release.draft === false &&
    release.prerelease === true &&
    release.html_url === 'https://github.com/' + repository + '/releases/tag/' + requested &&
    release.body?.split('\n').filter((line) => line === marker).length === 1 &&
    Number.isFinite(published) &&
    published <= now, 'The exact protected Daily is not public')
  require(mostRecentStable === null ||
    (semver.test(mostRecentStable) &&
      compareVersion(requested, mostRecentStable) >
        0), 'Stable must advance rather than replace or downgrade')
  require(Array.isArray(newerCandidates) &&
    newerCandidates.every(
      (candidate) => semver.test(candidate) && compareVersion(candidate, requested) <= 0
    ), 'A newer or ambiguous protected release candidate exists')
  require(mode === 'owner-manual' ||
    now - published >= 96 * 60 * 60 * 1000, 'The automatic Stable soak is not complete')
  return {
    tag: requested,
    sourceSha,
    workflowSha: sourceSha,
    runId: String(hostedRunId),
    runAttempt: 1,
  }
}
