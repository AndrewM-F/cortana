// Protected metadata-only preparation. No provider write, publisher label, channel, or binaries.
import { createHash, createPrivateKey } from 'node:crypto'
import { mkdir, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { Effect } from 'effect'
import { hostIo, runHostCli, runHostOperation } from './operation-effect.mjs'
import { runCiProcessEffect } from './ci-process.mjs'
import { publicationReader, withPublicationResponse } from './publication-http.mjs'
import { feed, repository } from '../../scripts/release/github-installer-plan.mjs'
import {
  admitExactPromotion,
  requireProtectedManualContext,
} from '../../scripts/release/stable-promotion-admission.mjs'
import {
  prepareStableDescriptors,
  verifyStableSource,
} from '../../scripts/release/stable-descriptor-source.mjs'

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
/** @type {(condition: unknown, reason: string) => asserts condition} */
const check = (condition, reason) => {
  if (!condition) throw new Error(reason)
}

/** @typedef {import('./publication-http.mjs').PublicationFetch} SourceReader */
/** @typedef {{name: string, allow_failure?: boolean}} Publisher */
/** @typedef {{name: string}} GitLabTag */
/** @typedef {{ref?: string, object?: {type?: string, sha?: string}}} GitHubTag */
/** @typedef {{id: number, draft?: boolean, prerelease?: boolean, tag_name?: unknown}} GitHubRelease */

/** @param {string} url @param {number} limit @param {SourceReader} reader */
function sourceBytes(url, limit, reader) {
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
        /** @type {Uint8Array[]} */
        const chunks = []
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

/** @param {string} url @param {SourceReader} reader */
function sourceJson(url, reader) {
  return sourceBytes(url, 2_000_000, reader).pipe(
    Effect.map((bytes) => /** @type {unknown} */ (JSON.parse(bytes.toString('utf8'))))
  )
}

/** @param {Uint8Array} configBytes @param {SourceReader} reader */
function inspectStableCandidateEffect(configBytes, reader) {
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
    const config = /** @type {Record<string, unknown>} */ (
      JSON.parse(configuration.toString('utf8'))
    )
    const [tag, pipeline, jobs, tags, hosted, githubTag, release, history, manifest] =
      /** @type {[unknown, unknown, Publisher[], GitLabTag[], unknown, GitHubTag, GitHubRelease, GitHubRelease[], unknown]} */ (
        yield* Effect.all(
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
        )
      )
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
    /** @param {unknown} mostRecentStable */
    const request = (mostRecentStable) =>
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
        /** @type {string[]} */ (config.dailyDiscoveryAssets),
        (name) =>
          sourceBytes(`${feed}${req.tag}/${name}`, 16 * 1024, reader).pipe(
            Effect.map((bytes) => /** @type {[string, Buffer]} */ ([name, bytes]))
          ),
        { concurrency: 'unbounded' }
      )
    )
    verifyStableSource({ config, identity, release, manifest, dailyBytes })
    return { config, identity, release, manifest, dailyBytes }
  })
}

/**
 * The public Promise inspection port. The signal is owned by its caller; no provider writes occur.
 * @param {Uint8Array} configBytes
 * @param {SourceReader} [reader]
 * @param {{signal?: AbortSignal}} [options]
 */
export function inspectStableCandidate(configBytes, reader = fetch, options) {
  return runHostOperation(inspectStableCandidateEffect(configBytes, reader), options)
}

function stageStableEffect() {
  return Effect.gen(function* () {
    check(
      process.platform === 'linux' && process.argv.length === 2,
      'Expected protected Linux Stable staging'
    )
    /** @type {Buffer[]} */
    const stdout = []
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
