import { createHash } from 'node:crypto'
import { mkdtemp, open, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Effect } from 'effect'
import {
  feed,
  installerPlan,
  releaseIdentity,
  repository,
} from '../../scripts/release/github-installer-plan.ts'
import { hostIo, hostNative, hostResource, hostSync, runHostOperation } from './operation-effect.ts'
import { publicationJson, publicationReader, withPublicationResponse } from './publication-http.ts'
import type { InstallerAsset } from '../../scripts/release/github-installer-plan.ts'
import type { HostOperationFailure } from './operation-effect.ts'

type GitHubRelease = {
  id: number
  tag_name: string
  body: string
  draft: boolean
  prerelease: boolean
  published_at?: string
  assets: unknown[]
}
type Preview = { runId: string; runAttempt: number; authorize: () => unknown }
type MirrorOptions = {
  tag: string
  source: string
  assets: InstallerAsset[]
  gh: (method: string, path: string, body?: unknown, optional?: boolean) => Promise<unknown>
  readPublic: (path: string) => Promise<unknown>
  upload: (id: number, asset: InstallerAsset, path: string) => Promise<void>
  prepare: (asset: InstallerAsset) => Promise<string>
  preview?: Preview
}
type PublicationEffect<A> = Effect.Effect<A, HostOperationFailure>
type MirrorEffectOptions = {
  tag: string
  source: string
  assets: InstallerAsset[]
  gh: (
    method: string,
    path: string,
    body?: unknown,
    optional?: boolean
  ) => PublicationEffect<unknown>
  readPublic: (path: string) => PublicationEffect<unknown>
  upload: (id: number, asset: InstallerAsset, path: string) => PublicationEffect<void>
  prepare: (asset: InstallerAsset) => PublicationEffect<string>
  preview?: Preview
}

const repoApi = `https://api.github.com/repos/${repository}`
function assert(condition: unknown, reason: string): asserts condition {
  if (!condition) throw new Error(reason)
}

function json(url: string, options: RequestInit = {}) {
  return withPublicationResponse(url, options, (response) =>
    Effect.gen(function* () {
      assert(response.ok, `Release service returned HTTP ${response.status}`)
      return yield* publicationJson(response)
    })
  )
}

function download(url: string, file: string, asset: InstallerAsset) {
  return withPublicationResponse(url, {}, (response) =>
    Effect.gen(function* () {
      assert(response.ok && response.body, `Installer download failed (HTTP ${response.status})`)
      const body = response.body
      let size = 0
      const digest = createHash('sha256')
      const reader = yield* publicationReader(body)
      yield* hostResource(
        hostNative(() => open(file, 'wx', 0o600)),
        (output) =>
          Effect.gen(function* () {
            for (;;) {
              const next = yield* hostIo(() => reader.read())
              if (next.done) break
              const chunk = next.value
              size += chunk.byteLength
              assert(size <= asset.size, 'Installer exceeds its declared size')
              digest.update(chunk)
              let offset = 0
              while (offset < chunk.byteLength) {
                const { bytesWritten } = yield* hostNative(() =>
                  output.write(chunk, offset, chunk.byteLength - offset)
                )
                assert(bytesWritten > 0, 'Installer write did not progress')
                offset += bytesWritten
              }
            }
          }),
        (output) => Effect.promise(() => output.close())
      )
      assert(
        size === asset.size && digest.digest('hex') === asset.sha256,
        'Installer checksum mismatch'
      )
    })
  )
}

export function mirrorPublishEffect(input: MirrorEffectOptions) {
  return Effect.gen(function* () {
    const { tag, source, assets, gh, readPublic, upload, prepare, preview } = input

    const marker = preview
      ? `<!-- cortana-hosted-unsigned-preview:${source}:${preview.runId}:${preview.runAttempt} -->`
      : `<!-- cortana-gitlab-installer-mirror:${source} -->`
    const commit = (yield* gh('GET', `/commits/tags/${tag}`)) as { sha?: string } | null
    assert(commit?.sha === source, 'GitHub has not mirrored the exact protected GitLab tag')
    const tagRef = (yield* gh('GET', `/git/ref/tags/${tag}`)) as { ref?: string } | null
    assert(tagRef?.ref === `refs/tags/${tag}`, 'GitHub tag is missing')
    let known = (yield* gh('GET', `/releases/tags/${tag}`, null, true)) as GitHubRelease | null
    // The by-tag API is for published releases. Find our exact earlier draft on retry.
    if (!known) {
      for (let page = 1; page <= 10; page++) {
        const rows = yield* gh('GET', `/releases?per_page=100&page=${page}`)
        assert(Array.isArray(rows) && rows.length <= 100, 'Invalid GitHub release page')
        const matching = rows.filter((x) => x.tag_name === tag)
        assert(
          matching.length <= 1 && !(known && matching.length),
          'GitHub tag has ambiguous releases'
        )
        known ??= matching[0]
        if (rows.length < 100) break
        assert(page < 10, 'GitHub draft lookup exceeded its bound')
      }
    }
    const body = preview
      ? `Cortana unsigned preview for ${tag}. macOS is not Developer ID signed/notarized and Windows is not Authenticode signed. Not Stable.\n\n${marker}`
      : `Verified Cortana installers built by GitLab for ${tag}.\n\n[Source release](https://gitlab.com/adea-ai/ade/cortana/-/releases/${tag})\n\n${marker}`
    preview?.authorize()
    const row =
      known ??
      ((yield* gh('POST', '/releases', {
        tag_name: tag,
        name: tag,
        body,
        draft: true,
        prerelease: true,
        make_latest: 'false',
      })) as GitHubRelease)
    assert(
      row?.tag_name === tag &&
        Number.isSafeInteger(row.id) &&
        row.id > 0 &&
        typeof row.body === 'string' &&
        row.body.split('\n').includes(marker),
      'Refusing to modify a GitHub release not owned by this mirror job'
    )
    const expected = new Map(assets.map((a) => [a.name, a]))
    const verifiedAssets = (rows: unknown) => {
      assert(Array.isArray(rows) && rows.length < 100, 'Unbounded GitHub asset list')
      const present = new Set()
      for (const r of rows) {
        const a = expected.get(r.name)
        assert(
          a &&
            !present.has(r.name) &&
            r.state === 'uploaded' &&
            r.size === a.size &&
            r.digest === `sha256:${a.sha256}`,
          'Existing GitHub asset is unexpected or has the wrong checksum'
        )
        present.add(r.name)
      }
      return present
    }
    const checkRemote = () =>
      Effect.map(gh('GET', `/releases/${row.id}/assets?per_page=100`), verifiedAssets)
    const verifyPublic = (prerelease: boolean) =>
      Effect.gen(function* () {
        const publicRelease = (yield* readPublic(`/releases/tags/${tag}`)) as GitHubRelease | null
        assert(
          publicRelease?.id === row.id &&
            publicRelease.tag_name === tag &&
            publicRelease.draft === false &&
            publicRelease.prerelease === prerelease,
          'Verified release is not visible to unauthenticated GitHub clients'
        )
        assert(
          verifiedAssets(publicRelease.assets).size === expected.size,
          'Public GitHub release is missing verified assets'
        )
        const publishedAt = publicRelease.published_at
        assert(
          typeof publishedAt === 'string' &&
            /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$/.test(publishedAt) &&
            Number.isFinite(Date.parse(publishedAt)) &&
            new Date(publishedAt).toISOString() === publishedAt.replace('Z', '.000Z'),
          'Public GitHub release is missing its canonical publication time'
        )
        return publishedAt
      })
    const existing = yield* checkRemote()
    if (row.draft === false) {
      assert(!preview || row.prerelease === true, 'Refusing to reuse a Stable release for preview')
      assert(existing.size === assets.length, 'Published GitHub release is incomplete')
      return yield* verifyPublic(row.prerelease)
    }
    assert(row.draft === true && row.prerelease === true, 'Unexpected release publication state')
    // Verify every missing installer before sending any bytes to GitHub.
    const prepared: [InstallerAsset, string][] = []
    for (const a of assets) {
      if (!existing.has(a.name)) prepared.push([a, yield* prepare(a)])
    }
    for (const [a, file] of prepared) yield* upload(row.id, a, file)
    assert(
      (yield* checkRemote()).size === assets.length,
      'GitHub has not verified the full installer set'
    )
    assert(
      ((yield* gh('GET', `/commits/tags/${tag}`)) as { sha?: string } | null)?.sha === source,
      'GitHub tag changed during upload'
    )
    preview?.authorize()
    const result = (yield* gh('PATCH', `/releases/${row.id}`, {
      draft: false,
      prerelease: true,
      make_latest: 'false',
    })) as GitHubRelease | null
    assert(
      result?.tag_name === tag && result.draft === false && result.prerelease === true,
      'GitHub prerelease did not publish'
    )
    return yield* verifyPublic(true)
  })
}
export function mirrorPublish(input: MirrorOptions) {
  return runHostOperation(
    mirrorPublishEffect({
      ...input,
      gh: (...args) => hostIo(() => input.gh(...args)),
      readPublic: (path) => hostIo(() => input.readPublic(path)),
      upload: (id, asset, path) => hostIo(() => input.upload(id, asset, path)),
      prepare: (asset) => hostIo(() => input.prepare(asset)),
    })
  )
}

function installerPublicationEffect(environment: NodeJS.ProcessEnv) {
  return Effect.gen(function* () {
    const { tag, source } = releaseIdentity(environment)
    const token = environment.ADEA_GITHUB_RELEASE_TOKEN
    assert(token, 'Missing protected GitHub release credential')
    const { dailyRequiredDownloadAssets: requiredDownloads } = JSON.parse(
      yield* hostIo(() => readFile('apps/desktop-electrobun/release-config.json', 'utf8'))
    )
    const [ledger, daily, release] = yield* Effect.all(
      ['index.json', 'channels/daily.json', `${tag}/release.json`].map((path) =>
        json(feed + path, { cache: 'no-store' })
      ),
      { concurrency: 'unbounded' }
    )
    const assets = installerPlan({ tag, source, requiredDownloads, ledger, daily, release })
    const headers = {
      authorization: `Bearer ${token}`,
      accept: 'application/vnd.github+json',
      'x-github-api-version': '2022-11-28',
    }
    yield* hostResource(
      hostNative(() => mkdtemp(join(tmpdir(), 'cortana-github-publish.'))),
      (scratch) =>
        Effect.gen(function* () {
          yield* mirrorPublishEffect({
            tag,
            source,
            assets,
            readPublic: (path) =>
              Effect.gen(function* () {
                // Public success must not depend on the publishing credential.
                for (let attempt = 0; attempt < 3; attempt++) {
                  const observed = yield* withPublicationResponse(
                    repoApi + path,
                    { cache: 'no-store' },
                    (response) =>
                      Effect.gen(function* () {
                        return {
                          status: response.status,
                          value: response.ok ? yield* publicationJson(response) : null,
                        }
                      })
                  )
                  if (observed.value !== null || observed.status !== 404 || attempt === 2)
                    return observed.value
                  yield* Effect.sleep(2_000)
                }
              }),
            gh: (method, path, body, optional = false) =>
              withPublicationResponse(
                repoApi + path,
                {
                  method,
                  headers: { ...headers, 'content-type': 'application/json' },
                  body: body == null ? undefined : JSON.stringify(body),
                },
                (response) =>
                  Effect.gen(function* () {
                    if (optional && response.status === 404) return null
                    assert(response.ok, `GitHub release operation returned HTTP ${response.status}`)
                    return yield* publicationJson(response)
                  })
              ),
            prepare: (asset) => {
              const file = join(scratch, asset.name)
              return download(`${feed}${tag}/${asset.name}`, file, asset).pipe(Effect.as(file))
            },
            upload: (id, asset, file) =>
              withPublicationResponse(
                `https://uploads.github.com/repos/${repository}/releases/${id}/assets?name=${encodeURIComponent(asset.name)}`,
                {
                  method: 'POST',
                  headers: {
                    ...headers,
                    'content-type': 'application/octet-stream',
                    'content-length': String(asset.size),
                  },
                  body: Bun.file(file),
                },
                (response) =>
                  hostSync(() => {
                    assert(
                      response.status === 201,
                      `GitHub installer upload returned HTTP ${response.status}`
                    )
                  })
              ),
          })
          console.log(`Verified GitHub Daily installers for Cortana ${tag}`)
        }),
      (scratch) => Effect.promise(() => rm(scratch, { recursive: true, force: true }))
    )
  })
}

export function runInstallerPublication(
  environment: NodeJS.ProcessEnv = process.env,
  signal?: AbortSignal
) {
  return runHostOperation(installerPublicationEffect(environment), { signal })
}
