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
export const FEED = 'https://adea.dev/releases/'
export const BUCKET = 'adea-releases'
const TAG = /^v(0|[1-9]\d{0,9})\.(0|[1-9]\d{0,9})\.(0|[1-9]\d{0,9})$/
const DIGEST = /^[0-9a-f]{64}$/
const NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,179}$/
const require = (test, message) => {
  if (!test) throw new Error(message)
}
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

export { publicFeed, advanceGithubDaily } from '../../tools/host/github-daily-feed.mjs'
