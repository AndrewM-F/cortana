// Protected metadata-only preparation. No provider write, publisher label, channel, or binaries.
import { createHash, createPrivateKey } from 'node:crypto'
import { mkdir, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { Effect } from 'effect'
import { hostIo, runHostCli, runHostOperation } from './operation-effect.ts'
import { runCiProcessEffect } from './ci-process.ts'
import { publicationReader, withPublicationResponse } from './publication-http.ts'
import { feed, repository } from '../../scripts/release/github-installer-plan.ts'
import {
  admitExactPromotion,
  requireProtectedManualContext,
} from '../../scripts/release/stable-promotion-admission.ts'
import {
  prepareStableDescriptors,
  verifyStableSource,
} from '../../scripts/release/stable-descriptor-source.ts'
import type { PublicationFetch } from './publication-http.ts'

// This request is reviewed in source, not supplied by arbitrary manual-job form values.
export const ownerRequest = Object.freeze({
  mode: 'owner-manual',
  tag: 'v0.95.15',
  sourceSha: '4f753a192a43efeb680f5bedfbbd4c34e5dc1e27',
  tagPipelineId: 3192986996,
  publisherJobId: 18929696189,
  hostedRunId: 49163800735,
  releaseId: 480840383,
})
const CORTANA = 'https://gitlab.com/api/v4/projects/88668306'
const GITHUB = `https://api.github.com/repos/${repository}`
const configPath = 'apps/desktop-electrobun/release-config.json'
const root = fileURLToPath(new URL('../../', import.meta.url))
const check: (condition: unknown, reason: string) => asserts condition = (
  condition,
  reason
): asserts condition => {
  if (!condition) throw new Error(reason)
}

type SourceReader = PublicationFetch
type Publisher = { name: string; allow_failure?: boolean }
type GitLabTag = { name: string }
type GitHubTag = { ref?: string; object?: { type?: string; sha?: string } }
type GitHubRelease = { id: number; draft?: boolean; prerelease?: boolean; tag_name?: unknown }

function sourceBytes(url: string, limit: number, reader: SourceReader) {
  return withPublicationResponse(
    url,
    { redirect: 'error', cache: 'no-store' },
    (response) =>
      Effect.gen(function* () {
        check(
          response.status === 200 && response.body,
          `Stable source read was refused: HTTP ${response.status}`
        )
        const input = yield* publicationReader(response.body)
        const chunks: Uint8Array[] = []
        let size = 0
        for (;;) {
          const next = yield* hostIo(() => input.read())
          if (next.done) break
          size += next.value.byteLength
          check(size <= limit, 'Stable source exceeds expected size')
          chunks.push(next.value)
        }
        check(size > 0, 'Missing Stable source')
        return Buffer.concat(chunks, size)
      }),
    { timeoutMs: 20_000, fetchImpl: reader }
  )
}

function sourceJson(url: string, reader: SourceReader) {
  return sourceBytes(url, 2_000_000, reader).pipe(
    Effect.map((bytes) => JSON.parse(bytes.toString('utf8')) as unknown)
  )
}

function inspectStableCandidateEffect(configBytes: Uint8Array, reader: SourceReader) {
  return Effect.gen(function* () {
    const req = ownerRequest
    const tagEndpoint = encodeURIComponent(req.tag)
    const configuration = yield* sourceBytes(
      `${CORTANA}/repository/files/${encodeURIComponent(configPath)}/raw?ref=${req.sourceSha}`,
      192 * 1024,
      reader
    )
    check(
      Buffer.from(configBytes).equals(configuration),
      'Stable trust differs from the exact published checkout'
    )
    const config = JSON.parse(configuration.toString('utf8')) as Record<string, unknown>
    const [tag, pipeline, jobs, tags, hosted, githubTag, release, history, manifest] =
      (yield* Effect.all(
        [
          sourceJson(`${CORTANA}/repository/tags/${tagEndpoint}`, reader),
          sourceJson(`${CORTANA}/pipelines/${req.tagPipelineId}`, reader),
          sourceJson(
            `${CORTANA}/pipelines/${req.tagPipelineId}/jobs?include_retried=true&per_page=100`,
            reader
          ),
          sourceJson(`${CORTANA}/repository/tags?per_page=100`, reader),
          sourceJson(`${GITHUB}/actions/runs/${req.hostedRunId}`, reader),
          sourceJson(`${GITHUB}/git/ref/tags/${tagEndpoint}`, reader),
          sourceJson(`${GITHUB}/releases/tags/${tagEndpoint}`, reader),
          sourceJson(`${GITHUB}/releases?per_page=100`, reader),
          sourceJson(`${feed}${req.tag}/release.json`, reader),
        ],
        { concurrency: 'unbounded' }
      )) as [
        unknown,
        unknown,
        Publisher[],
        GitLabTag[],
        unknown,
        GitHubTag,
        GitHubRelease,
        GitHubRelease[],
        unknown,
      ]
    check(
      [jobs, tags, history].every((rows) => Array.isArray(rows) && rows.length < 100) &&
        githubTag.ref === 'refs/tags/' + req.tag &&
        githubTag.object?.type === 'commit' &&
        release.id === req.releaseId,
      'Stable provider results are incomplete or unexpected'
    )
    const publishers = jobs.filter(({ name }) => name === 'desktop-github-publish')
    check(
      publishers.length === 1 && publishers[0].allow_failure === false,
      'Ambiguous protected publisher job'
    )
    const releaseTags = tags
      .filter(({ name }) => /^v\d+\.\d+\.\d+$/.test(name))
      .map(({ name }) => name)
    const stable = history.filter((row) => !row.draft && !row.prerelease)
    const githubTagSha = githubTag.object.sha
    // Check every published Stable, not only the repository's selected Latest label.
    const request = (mostRecentStable: unknown) =>
      admitExactPromotion({
        request: req,
        tag,
        pipeline,
        publisher: publishers[0],
        hosted,
        release,
        githubTagSha,
        mostRecentStable,
        newerCandidates: releaseTags,
        now: Date.now(),
      })
    for (const { tag_name } of stable) {
      check(typeof tag_name === 'string' && tag_name.length > 0, 'Missing prior Stable identity')
      request(tag_name)
    }
    const identity = request(null)
    check(
      Array.isArray(config.dailyDiscoveryAssets) &&
        config.dailyDiscoveryAssets.length === 5 &&
        config.dailyDiscoveryAssets.every((name) =>
          /^daily-(macos-(arm64|x64)|windows-x64|linux-(arm64|x64))\.json$/.test(name)
        ),
      'Invalid Daily descriptor inventory'
    )
    const dailyBytes = new Map(
      yield* Effect.forEach(
        config.dailyDiscoveryAssets as string[],
        (name) =>
          sourceBytes(`${feed}${req.tag}/${name}`, 16 * 1024, reader).pipe(
            Effect.map((bytes) => [name, bytes] as [string, Buffer])
          ),
        { concurrency: 'unbounded' }
      )
    )
    verifyStableSource({ config, identity, release, manifest, dailyBytes })
    return { config, identity, release, manifest, dailyBytes }
  })
}

/** The public Promise inspection port. The signal is owned by its caller; no provider writes occur. */
export function inspectStableCandidate(
  configBytes: Uint8Array,
  reader: SourceReader = fetch,
  options?: { signal?: AbortSignal }
) {
  return runHostOperation(inspectStableCandidateEffect(configBytes, reader), options)
}

function stageStableEffect() {
  return Effect.gen(function* () {
    check(
      process.platform === 'linux' && process.argv.length === 2,
      'Expected protected Linux Stable staging'
    )
    const stdout: Buffer[] = []
    let size = 0
    const checkout = yield* runCiProcessEffect({
      command: 'git',
      args: ['rev-parse', 'HEAD'],
      cwd: root,
      timeoutMs: 10_000,
      onChunk: (stream, chunk) => {
        if (stream !== 'stdout') return
        size += chunk.length
        if (size > 2_000) throw new Error('Stable checkout output exceeded its limit')
        stdout.push(chunk)
      },
    })
    check(
      checkout.code === 0 && !checkout.error && !checkout.timedOut,
      'Could not verify the Stable staging checkout'
    )
    requireProtectedManualContext(process.env, Buffer.concat(stdout).toString('utf8').trim())
    const configuration = yield* Effect.uninterruptible(
      hostIo(() => Bun.file(join(root, configPath)).arrayBuffer())
    )
    const input = yield* inspectStableCandidateEffect(new Uint8Array(configuration), fetch)
    // Once admitted, finish the local metadata batch before the CLI observes interruption.
    yield* Effect.uninterruptible(
      Effect.gen(function* () {
        // Only the protected job sees this value, and only after independent source proof.
        const key = createPrivateKey(
          Buffer.from(process.env.DESKTOP_UPDATE_SIGNING_KEY_B64 ?? '', 'base64')
        )
        const descriptors = prepareStableDescriptors({ ...input, privateKey: key })
        const directory = join(root, 'stable-descriptor-stage')
        yield* hostIo(() => mkdir(directory, { mode: 0o700 }))
        for (const { name, bytes } of descriptors)
          yield* hostIo(() => writeFile(join(directory, name), bytes, { flag: 'wx', mode: 0o600 }))
        yield* hostIo(() =>
          writeFile(
            join(directory, 'stable-stage.json'),
            JSON.stringify({
              schema: 'cortana/stable-descriptor-stage/v1',
              tag: input.identity.tag,
              sourceSha: input.identity.sourceSha,
              buildRunId: input.identity.runId,
              releaseId: input.release.id,
              gitlabJobId: process.env.CI_JOB_ID,
              releaseAuthorized: false,
              assets: descriptors.map(({ name, bytes }) => ({
                name,
                size: Buffer.byteLength(bytes),
                sha256: createHash('sha256').update(bytes).digest('hex'),
              })),
            }) + '\n',
            { flag: 'wx', mode: 0o600 }
          )
        )
      })
    )
  })
}

export function runStableStaging() {
  return runHostCli((signal) => runHostOperation(stageStableEffect(), { signal }))
}
