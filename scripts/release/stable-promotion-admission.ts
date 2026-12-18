const repository = 'AndrewM-F/cortana'
const projectId = 88668306
const semver = /^v(0|[1-9][0-9]{0,9})\.(0|[1-9][0-9]{0,9})\.(0|[1-9][0-9]{0,9})$/
const commit = /^[a-f0-9]{40}$/
const id = (n: unknown): n is number => Number.isSafeInteger(n) && (n as number) > 0
function require(ok: unknown, reason: string): asserts ok {
  if (!ok) throw new Error(reason)
}

// Provider records as the admission expects them; every field is checked before it is trusted.
type PromotionRequest = {
  mode: string
  tag: string
  sourceSha: string
  tagPipelineId: number
  publisherJobId: number
  hostedRunId: number
}
type GitLabTag = { name?: string; protected?: boolean; commit?: { id?: string } }
type GitLabPipeline = {
  id?: number
  project_id?: number
  source?: string
  tag?: boolean
  sha?: string
  ref?: string
  status?: string
}
type GitLabJob = {
  id?: number
  name?: string
  status?: string
  tag?: boolean
  ref?: string
  commit?: { id?: string }
  pipeline?: GitLabPipeline
}
type HostedRun = {
  id?: number
  event?: string
  repository?: { full_name?: string }
  head_repository?: { full_name?: string }
  path?: string
  head_sha?: string
  run_attempt?: number
  status?: string
  conclusion?: string
}
type GitHubRelease = {
  id?: number
  tag_name?: string
  draft?: boolean
  prerelease?: boolean
  html_url?: string
  body?: string
  published_at: string
}
type PromotionInput = {
  request: unknown
  tag: unknown
  pipeline: unknown
  publisher: unknown
  hosted: unknown
  release: unknown
  githubTagSha: unknown
  mostRecentStable: unknown
  newerCandidates: unknown
  now: number
}

function compareVersion(a: string, b: string) {
  const aParts = semver.exec(a)!.slice(1).map(Number)
  const bParts = semver.exec(b)!.slice(1).map(Number)
  return aParts.findIndex((part, i) => part !== bParts[i]) === -1
    ? 0
    : (aParts.map((part, i) => part - bParts[i]).find((delta) => delta !== 0) as number)
}

export function requireProtectedManualContext(
  env: Record<string, string | undefined>,
  checkout: string
) {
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
}: PromotionInput) {
  const {
    mode,
    tag: requested,
    sourceSha,
    tagPipelineId,
    publisherJobId,
    hostedRunId,
  } = request as PromotionRequest
  require(['owner-manual', 'automatic'].includes(mode) &&
    semver.test(requested) &&
    commit.test(sourceSha) &&
    id(tagPipelineId) &&
    id(publisherJobId) &&
    id(hostedRunId) &&
    Number.isSafeInteger(now), 'Invalid exact promotion request')
  const gitlabTag = tag as GitLabTag | null | undefined
  const gitlabPipeline = pipeline as GitLabPipeline | null | undefined
  const gitlabPublisher = publisher as GitLabJob | null | undefined
  const hostedRun = hosted as HostedRun | null | undefined
  const githubRelease = release as GitHubRelease | null | undefined
  require(gitlabTag?.name === requested &&
    gitlabTag.protected === true &&
    gitlabTag.commit?.id === sourceSha &&
    githubTagSha === sourceSha, 'GitLab and GitHub did not attest the same protected tag')
  require(gitlabPipeline?.id === tagPipelineId &&
    gitlabPipeline.project_id === projectId &&
    gitlabPipeline.source === 'api' &&
    gitlabPipeline.tag === true &&
    gitlabPipeline.sha === sourceSha &&
    gitlabPipeline.ref === requested &&
    gitlabPipeline.status === 'success' &&
    gitlabPublisher?.id === publisherJobId &&
    gitlabPublisher.name === 'desktop-github-publish' &&
    gitlabPublisher.status === 'success' &&
    gitlabPublisher.tag === true &&
    gitlabPublisher.ref === requested &&
    gitlabPublisher.commit?.id === sourceSha &&
    gitlabPublisher.pipeline?.project_id === projectId &&
    gitlabPublisher.pipeline.id === tagPipelineId &&
    gitlabPublisher.pipeline.sha === sourceSha &&
    gitlabPublisher.pipeline.ref === requested &&
    gitlabPublisher.pipeline.source === 'api', 'The exact protected GitLab publisher did not pass')
  require(hostedRun?.id === hostedRunId &&
    hostedRun.event === 'workflow_dispatch' &&
    hostedRun.repository?.full_name === repository &&
    hostedRun.head_repository?.full_name === repository &&
    hostedRun.path === '.github/workflows/desktop-release.yml' &&
    hostedRun.head_sha === sourceSha &&
    hostedRun.run_attempt === 1 &&
    hostedRun.status === 'completed' &&
    hostedRun.conclusion === 'success', 'The exact original hosted workflow did not pass')
  const marker = '<!-- cortana-hosted-unsigned-preview:' + sourceSha + ':' + hostedRunId + ':1 -->'
  const published = Date.parse(githubRelease?.published_at ?? '')
  require(githubRelease?.tag_name === requested &&
    id(githubRelease.id) &&
    githubRelease.draft === false &&
    githubRelease.prerelease === true &&
    githubRelease.html_url === 'https://github.com/' + repository + '/releases/tag/' + requested &&
    githubRelease.body?.split('\n').filter((line: string) => line === marker).length === 1 &&
    Number.isFinite(published) &&
    published <= now, 'The exact protected Daily is not public')
  require(mostRecentStable === null ||
    (typeof mostRecentStable === 'string' &&
      semver.test(mostRecentStable) &&
      compareVersion(requested, mostRecentStable) >
        0), 'Stable must advance rather than replace or downgrade')
  require(Array.isArray(newerCandidates) &&
    newerCandidates.every(
      (candidate: unknown) =>
        typeof candidate === 'string' &&
        semver.test(candidate) &&
        compareVersion(candidate, requested) <= 0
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
