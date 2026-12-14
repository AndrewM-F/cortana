// Protected metadata-only preparation. No provider write, publisher label, channel, or binaries.
import { spawnSync } from 'node:child_process'
import { createHash, createPrivateKey } from 'node:crypto'
import { mkdir, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { feed, repository } from './github-installer-plan.mjs'
import {
  admitExactPromotion,
  requireProtectedManualContext,
} from './stable-promotion-admission.mjs'
import { prepareStableDescriptors, verifyStableSource } from './stable-descriptor-source.mjs'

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
const check = (condition, reason) => {
  if (!condition) throw new Error(reason)
}

async function sourceBytes(url, limit, reader) {
  const response = await reader(url, {
    redirect: 'error',
    cache: 'no-store',
    signal: AbortSignal.timeout(20_000),
  })
  check(
    response.status === 200 && response.body,
    `Stable source read was refused: HTTP ${response.status}`
  )
  const chunks = []
  let size = 0
  for await (const chunk of response.body) {
    size += chunk.byteLength
    check(size <= limit, 'Stable source exceeds expected size')
    chunks.push(chunk)
  }
  check(size > 0, 'Missing Stable source')
  return Buffer.concat(chunks, size)
}

async function sourceJson(url, reader) {
  return JSON.parse((await sourceBytes(url, 2_000_000, reader)).toString('utf8'))
}

export async function inspectStableCandidate(configBytes, reader = fetch) {
  const req = ownerRequest
  const tagEndpoint = encodeURIComponent(req.tag)
  const configuration = await sourceBytes(
    `${CORTANA}/repository/files/${encodeURIComponent(configPath)}/raw?ref=${req.sourceSha}`,
    192 * 1024,
    reader
  )
  check(
    Buffer.from(configBytes).equals(configuration),
    'Stable trust differs from the exact published checkout'
  )
  const config = JSON.parse(configuration.toString('utf8'))
  const [tag, pipeline, jobs, tags, hosted, githubTag, release, history, manifest] =
    await Promise.all([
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
    ])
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
  // Check every published Stable, not only the repository's selected Latest label.
  const request = (mostRecentStable) =>
    admitExactPromotion({
      request: req,
      tag,
      pipeline,
      publisher: publishers[0],
      hosted,
      release,
      githubTagSha: githubTag.object.sha,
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
    await Promise.all(
      config.dailyDiscoveryAssets.map(async (name) => [
        name,
        await sourceBytes(`${feed}${req.tag}/${name}`, 16 * 1024, reader),
      ])
    )
  )
  verifyStableSource({ config, identity, release, manifest, dailyBytes })
  return { config, identity, release, manifest, dailyBytes }
}

async function main() {
  check(
    process.platform === 'linux' && process.argv.length === 2,
    'Expected protected Linux Stable staging'
  )
  const checkout = spawnSync('git', ['rev-parse', 'HEAD'], {
    cwd: root,
    encoding: 'utf8',
    timeout: 10_000,
    maxBuffer: 2_000,
  })
  check(checkout.status === 0 && !checkout.error, 'Could not verify the Stable staging checkout')
  requireProtectedManualContext(process.env, checkout.stdout.trim())
  const input = await inspectStableCandidate(
    new Uint8Array(await Bun.file(join(root, configPath)).arrayBuffer())
  )
  // Only the protected job sees this value, and only after independent source proof.
  const key = createPrivateKey(
    Buffer.from(process.env.DESKTOP_UPDATE_SIGNING_KEY_B64 ?? '', 'base64')
  )
  const descriptors = prepareStableDescriptors({ ...input, privateKey: key })
  const directory = join(root, 'stable-descriptor-stage')
  await mkdir(directory, { mode: 0o700 })
  for (const { name, bytes } of descriptors)
    await writeFile(join(directory, name), bytes, { flag: 'wx', mode: 0o600 })
  await writeFile(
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
}

if (import.meta.main) {
  try {
    await main()
    console.log('Verified five Cortana Stable descriptors in protected staging; no public change')
  } catch {
    console.error(
      'Stable staging refused: protected context, exact release evidence or signing did not match'
    )
    process.exitCode = 1
  }
}
