// Moves the adea.dev Daily channel to a release the protected job has just published on GitHub.
// The binaries stay on GitHub. R2 gets only metadata, in this order:
//   1. <app>/<tag>/release.json: every published GitHub asset with its size and SHA-256. It is
//      immutable, and an existing one with other bytes stops the run.
//   2. <app>/index.json: the release ledger.
//   3. An anonymous readback through https://adea.dev/releases/ of release.json, every signed
//      Daily descriptor (bytes must hash to the listed SHA-256) and a one-byte range of every
//      updater archive. The site serves listed GitHub assets for a tag whose R2 folder holds only
//      release.json (adea-ai/misc/site worker/github-receipt-origin.ts).
//   4. <app>/channels/daily.json last, with the same bytes as release.json. A newer Daily is never
//      replaced by an older tag.
// Any failure leaves the previous pointer in place. A rerun is idempotent.
import { createHash } from 'node:crypto'

export const FEED = 'https://adea.dev/releases/'
export const BUCKET = 'adea-releases'
const TAG = /^v(0|[1-9]\d{0,9})\.(0|[1-9]\d{0,9})\.(0|[1-9]\d{0,9})$/
const SHA = /^[0-9a-f]{40}$/
const DIGEST = /^[0-9a-f]{64}$/
const NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,179}$/
const APPS = { adea: 'Adea', cortana: 'Cortana' }
const require = (test, message) => {
  if (!test) throw new Error(message)
}
const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex')
const version = (tag) => TAG.exec(tag)?.slice(1).map(Number) ?? null
const newer = (a, b) => {
  const [x, y] = [version(a), version(b)]
  return x[0] - y[0] || x[1] - y[1] || x[2] - y[2]
}

/** The release.json bytes for a published tag: rows sorted by name, one per asset. */
export function releaseDocument({ tag, publishedAt, assets }) {
  require(TAG.test(tag ?? ''), 'Invalid release tag')
  require(Number.isFinite(Date.parse(publishedAt ?? '')), 'Invalid publication time')
  require(Array.isArray(assets) && assets.length > 0, 'A release needs assets')
  const rows = assets
    .map(({ name, size, sha256: digest }) => ({ name, size, sha256: digest }))
    .toSorted((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0))
  for (const [index, row] of rows.entries()) {
    require(NAME.test(row.name ?? '') &&
      row.name !== 'release.json' &&
      Number.isSafeInteger(row.size) &&
      row.size > 0 &&
      DIGEST.test(row.sha256 ?? ''), `Invalid release asset row ${row.name}`)
    require(index === 0 || rows[index - 1].name !== row.name, `Duplicate release asset ${row.name}`)
  }
  return `${JSON.stringify({ tag, channel: 'daily', publishedAt, assets: rows }, null, 2)}\n`
}

/** The ledger with this release added once, newest first. */
export function ledgerDocument(current, { app, tag, sourceSha, publishedAt }) {
  const ledger = current === null ? { schema: 1, app, releases: [] } : JSON.parse(current)
  require(ledger?.schema === 1 &&
    ledger.app === app &&
    Array.isArray(ledger.releases), 'The release ledger has an unexpected shape')
  const listed = ledger.releases.filter((row) => row?.tag === tag)
  require(listed.length <= 1, `The ledger lists ${tag} more than once`)
  if (listed.length === 1) {
    require(listed[0].sourceSha === sourceSha, `The ledger names another commit for ${tag}`)
    return null
  }
  const releases = [
    ...ledger.releases,
    { tag, kind: 'daily', version: tag.slice(1), sourceSha, publishedAt },
  ].toSorted((a, b) => newer(b.tag, a.tag))
  return JSON.stringify({ ...ledger, releases })
}

/** An R2 (S3 API) store for the release bucket, from the protected job's environment. */
export function r2Store(env, Client = globalThis.Bun?.S3Client) {
  const account = env.CLOUDFLARE_ACCOUNT_ID
  require(/^[0-9a-f]{32}$/.test(account ?? '') &&
    env.R2_ACCESS_KEY_ID &&
    env.R2_SECRET_ACCESS_KEY, 'Missing protected R2 release feed credentials (CLOUDFLARE_ACCOUNT_ID, R2_ACCESS_KEY_ID, R2_SECRET_ACCESS_KEY)')
  require(typeof Client === 'function', 'This runtime has no S3 client')
  const client = new Client({
    accessKeyId: env.R2_ACCESS_KEY_ID,
    secretAccessKey: env.R2_SECRET_ACCESS_KEY,
    endpoint: `https://${account}.r2.cloudflarestorage.com`,
    bucket: BUCKET,
    region: 'auto',
  })
  return {
    async read(key) {
      const file = client.file(key)
      if (!(await file.exists())) return null
      return file.text()
    },
    async write(key, text) {
      await client.write(key, text, { type: 'application/json' })
    },
  }
}

/** Anonymous reads of the public feed, as clients see it. */
export function publicFeed(fetchImpl = fetch, feed = FEED) {
  return async (path, headers = {}) => {
    const response = await fetchImpl(feed + path, {
      headers: { 'cache-control': 'no-cache', ...headers },
      redirect: 'error',
      signal: AbortSignal.timeout(60_000),
    })
    const bytes = new Uint8Array(await response.arrayBuffer())
    return { status: response.status, headers: response.headers, bytes }
  }
}

function sameAssets(served, expected) {
  if (!Array.isArray(served) || served.length !== expected.length) return false
  const byName = new Map(served.map((row) => [row?.name, row]))
  return expected.every(
    (row) => byName.get(row.name)?.size === row.size && byName.get(row.name)?.sha256 === row.sha256
  )
}

async function verifyPublic({ app, tag, document, rows, readPublic, attempts, wait }) {
  const title = APPS[app]
  const checks = [
    async () => {
      // The same assets, by name, size and digest. A pinned cohort may be served from the site's
      // own reviewed copy with other formatting.
      const { status, bytes } = await readPublic(`${app}/${tag}/release.json`)
      const served = status === 200 ? JSON.parse(new TextDecoder().decode(bytes)) : null
      return served?.tag === tag && sameAssets(served.assets, JSON.parse(document).assets)
    },
    ...rows
      .filter(({ name }) => /^daily-[a-z0-9-]+\.json$/.test(name))
      .map((row) => async () => {
        const { status, bytes } = await readPublic(`${app}/${tag}/${row.name}`)
        return status === 200 && bytes.length === row.size && sha256(bytes) === row.sha256
      }),
    ...rows
      .filter(({ name }) => name.startsWith(`${title}-${tag}-`) && name.endsWith('.tar.zst'))
      .map((row) => async () => {
        const { status, headers } = await readPublic(`${app}/${tag}/${row.name}`, {
          range: 'bytes=0-0',
        })
        return status === 206 && headers.get('content-range') === `bytes 0-0/${row.size}`
      }),
  ]
  require(checks.length > 1, `${tag} has no Daily updater descriptors to verify`)
  for (const check of checks) {
    let passed = false
    for (let attempt = 0; attempt < attempts && !passed; attempt++) {
      if (attempt) await wait(attempt)
      passed = await check().catch(() => false)
    }
    require(passed, `adea.dev does not serve the published ${tag} assets yet; Daily not moved`)
  }
}

/** Publishes the metadata, verifies it publicly, then moves Daily. Returns what it did. */
export async function advanceGithubDaily({
  app,
  tag,
  sourceSha,
  publishedAt,
  assets,
  store,
  readPublic,
  log = console.log,
  attempts = 5,
  wait = (attempt) => new Promise((done) => setTimeout(done, 5000 * attempt)),
}) {
  require(Object.hasOwn(APPS, app), 'Unknown desktop app')
  require(SHA.test(sourceSha ?? ''), 'Invalid source commit')
  const document = releaseDocument({ tag, publishedAt, assets })
  const rows = JSON.parse(document).assets
  const releaseKey = `${app}/${tag}/release.json`
  const existing = await store.read(releaseKey)
  if (existing === null) await store.write(releaseKey, document)
  else {
    const prior = JSON.parse(existing)
    // A rerun keeps the first publication time; any other difference is refused.
    require(releaseDocument({ tag, publishedAt: prior.publishedAt, assets }) ===
      existing, `${releaseKey} already exists with other assets`)
  }
  const published = await store.read(releaseKey)
  require(published !== null, `${releaseKey} did not read back`)
  const ledgerKey = `${app}/index.json`
  const ledger = ledgerDocument(await store.read(ledgerKey), {
    app,
    tag,
    sourceSha,
    publishedAt: JSON.parse(published).publishedAt,
  })
  if (ledger !== null) await store.write(ledgerKey, ledger)
  await verifyPublic({ app, tag, document: published, rows, readPublic, attempts, wait })
  const channelKey = `${app}/channels/daily.json`
  const current = await store.read(channelKey)
  const currentTag = current === null ? null : JSON.parse(current)?.tag
  if (currentTag && TAG.test(currentTag) && newer(currentTag, tag) > 0) {
    log(`Daily stays on ${currentTag}: it is newer than ${tag}`)
    return { advanced: false, daily: currentTag }
  }
  if (current !== published) await store.write(channelKey, published)
  require((await store.read(channelKey)) === published, `${channelKey} did not read back`)
  log(`Daily now points to ${app} ${tag}`)
  return { advanced: true, daily: tag }
}
