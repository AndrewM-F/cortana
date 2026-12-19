import { readFileSync } from 'node:fs'
import { expect, test } from 'bun:test'
import { installerPlan, releaseIdentity } from './github-installer-plan.ts'
import { mirrorPublish } from './github-installer-publish.ts'

const tag = 'v1.2.3'
const source = 'a'.repeat(40)
const when = '2026-12-07T12:00:00.000Z'
const requiredDownloads = JSON.parse(
  readFileSync(
    new URL('../../apps/desktop-electrobun/release-config.json', import.meta.url),
    'utf8'
  )
).dailyRequiredDownloadAssets
const installers = [
  'macos-arm64.dmg',
  'macos-x64.dmg',
  'windows-x64-Setup.exe',
  'linux-x64.AppImage',
  'linux-x64.deb',
  'linux-arm64.AppImage',
  'linux-arm64.deb',
]
const fixture = () => {
  const assets = installers.map((suffix, n) => ({
    name: `Cortana-${tag}-${suffix}`,
    size: 100 + n,
    sha256: String(n + 1).repeat(64),
  }))
  return {
    tag,
    source,
    ledger: {
      app: 'cortana',
      releases: [{ tag, sourceSha: source, kind: 'daily', publishedAt: when }],
    },
    requiredDownloads: structuredClone(requiredDownloads),
    daily: { tag, channel: 'daily', publishedAt: when, assets: structuredClone(assets) },
    release: { tag, channel: 'daily', publishedAt: when, assets: structuredClone(assets) },
  }
}

test('requires a protected Cortana release tag, never a dry run', () => {
  const env = {
    CI: 'true',
    CI_PROJECT_ID: '88668306',
    CORTANA_GITHUB_INSTALLERS_ENABLED: '1',
    CI_COMMIT_REF_PROTECTED: 'true',
    CI_COMMIT_TAG: tag,
    CI_COMMIT_SHA: source,
  }
  expect(releaseIdentity(env)).toEqual({ tag, source })
  for (const override of [
    { CI_PROJECT_ID: '88672280' },
    { CORTANA_GITHUB_INSTALLERS_ENABLED: '0' },
    { CI_COMMIT_REF_PROTECTED: 'false' },
    { DESKTOP_RELEASE_DRY_RUN: '1' },
    { CI_COMMIT_TAG: 'main' },
    { SHADOW_EXPECTED_SHA: source },
    { ADEA_QUALIFICATION: '1' },
  ]) {
    expect(() => releaseIdentity({ ...env, ...override })).toThrow('protected Cortana')
  }
})

test('selects the checked public installers, excluding updater archives and CLI files', () => {
  expect(requiredDownloads).toEqual(installers.map((s) => `Cortana-{tag}-${s}`))
  const f = fixture()
  const extra = { name: `Cortana-${tag}-linux-x64.tar.zst`, size: 55, sha256: '0'.repeat(64) }
  for (const rows of [f.daily.assets, f.release.assets]) rows.push(extra)
  expect(installerPlan(f).map((a) => a.name)).toHaveLength(7)
})

test('requires complete exact-tag Daily and GitLab commit agreement', () => {
  for (const change of [
    (f) => {
      f.daily.channel = 'stable'
    },
    (f) => {
      // A partial version is still refused when both manifest catalogs agree.
      f.daily.assets.pop()
      f.release.assets.pop()
    },
    (f) => {
      f.daily.tag = 'v1.2.2'
    },
    (f) => {
      f.ledger.releases[0].sourceSha = 'b'.repeat(40)
    },
    (f) => {
      f.ledger.releases.push(f.ledger.releases[0])
    },
    (f) => {
      f.release.assets[0].sha256 = 'f'.repeat(64)
    },
    (f) => {
      f.requiredDownloads.length = 0
    },
    (f) => {
      f.requiredDownloads.push(f.requiredDownloads[0])
    },
    (f) => {
      for (const list of [f.release.assets, f.daily.assets]) list[0].size = 2 * 1024 ** 3
    },
  ]) {
    const f = fixture()
    change(f)
    expect(() => installerPlan(f)).toThrow()
  }
})

const publicTime = '2026-12-15T11:54:17Z'

function remote(options = {}) {
  const assets = installerPlan(fixture())
  const events = []
  const stored = []
  const marker = `<!-- cortana-gitlab-installer-mirror:${source} -->`
  let row = options.draft
    ? { id: 9, body: marker, tag_name: tag, draft: true, prerelease: true }
    : null
  if (options.badAsset)
    stored.push({ name: assets[0].name, size: assets[0].size, digest: 'bad', state: 'uploaded' })
  return {
    assets,
    events,
    args: {
      tag,
      source,
      assets,
      gh: async (method, path, body) => {
        events.push(`${method} ${path}`)
        if (path === `/commits/tags/${tag}`)
          return { sha: options.badTag ? 'b'.repeat(40) : source }
        if (path === `/git/ref/tags/${tag}`) return { ref: `refs/tags/${tag}` }
        if (path.startsWith('/releases/tags/')) return row?.draft === false ? row : null
        if (path.startsWith('/releases?')) return row ? [row] : []
        if (method === 'POST') {
          expect(body).toMatchObject({ name: tag, prerelease: true, make_latest: 'false' })
          row = { ...body, id: 9 }
          return row
        }
        if (path.includes('/assets?')) return stored
        if (method === 'PATCH') {
          row = { ...row, ...body }
          return row
        }
        throw new Error('unexpected request')
      },
      readPublic: async (path) => {
        events.push(`public ${path}`)
        if (options.hidden) return null
        return {
          ...row,
          assets: options.publicMissing ? stored.slice(1) : stored,
          published_at: Object.hasOwn(options, 'publishedAt') ? options.publishedAt : publicTime,
        }
      },
      prepare: async (a) => {
        events.push(`verified ${a.name}`)
        if (options.badDownload) throw new Error('checksum')
        return a.name
      },
      upload: async (_id, a) => {
        events.push(`upload ${a.name}`)
        stored.push({ ...a, digest: `sha256:${a.sha256}`, state: 'uploaded' })
      },
    },
  }
}

test('verifies the full set before the first upload, then publishes and retries cleanly', async () => {
  const r = remote()
  expect(await mirrorPublish(r.args)).toBe(publicTime)
  const firstUpload = r.events.findIndex((x) => x.startsWith('upload '))
  expect(r.events.slice(0, firstUpload).filter((x) => x.startsWith('verified '))).toHaveLength(7)
  expect(r.events.slice(-2)).toEqual(['PATCH /releases/9', `public /releases/tags/${tag}`])
  r.events.length = 0
  expect(await mirrorPublish(r.args)).toBe(publicTime)
  expect(r.events.some((x) => /^(POST|PATCH|upload)/.test(x))).toBe(false)
})

test('resumes a draft by tag, but stops before writes when the source tag differs', async () => {
  const r = remote({ draft: true })
  await mirrorPublish(r.args)
  expect(r.events).not.toContain('POST /releases')
  const invalid = remote({ badTag: true })
  await expect(mirrorPublish(invalid.args)).rejects.toThrow('exact protected GitLab tag')
  expect(invalid.events).toEqual([`GET /commits/tags/${tag}`])
})

test('leaves a draft unpublished on a checksum mismatch or an unexpected remote asset', async () => {
  for (const o of [{ badDownload: true }, { draft: true, badAsset: true }]) {
    const r = remote(o)
    await expect(mirrorPublish(r.args)).rejects.toThrow()
    expect(r.events.some((x) => /^(PATCH|upload)/.test(x))).toBe(false)
  }
})

test('does not count a private-only or incomplete GitHub release as publicly verified', async () => {
  for (const [options, message] of [
    [{ hidden: true }, 'not visible to unauthenticated'],
    [{ publicMissing: true }, 'missing verified assets'],
    [{ publishedAt: undefined }, 'missing its canonical publication time'],
    [{ publishedAt: '2026-02-30T12:00:00Z' }, 'missing its canonical publication time'],
  ]) {
    const r = remote(options)
    await expect(mirrorPublish(r.args)).rejects.toThrow(message)
    r.events.length = 0
    await expect(mirrorPublish(r.args)).rejects.toThrow(message)
    expect(r.events.some((x) => /^(POST|PATCH|upload)/.test(x))).toBe(false)
  }
})
