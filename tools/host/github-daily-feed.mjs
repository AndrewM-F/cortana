import { createHash } from 'node:crypto'
import { Effect } from 'effect'
import { FEED, ledgerDocument, releaseDocument } from '../../scripts/release/github-daily-feed.mjs'
import { hostIo, hostNative, hostSync, runHostOperation } from './operation-effect.mjs'
import { publicationReader, withPublicationResponse } from './publication-http.mjs'

/** @typedef {{name: string, size: number, sha256: string}} Asset */
/** @typedef {{status: number, headers: Headers, bytes: Uint8Array}} PublicResult */
/** @typedef {{read(key: string): Promise<string | null>, write(key: string, text: string): Promise<void>}} Store */
/** @typedef {(path: string, headers?: Record<string, string>) => Promise<PublicResult>} PublicReader */
/** @typedef {(path: string, headers?: Record<string, string>) => Effect.Effect<PublicResult, import('./operation-effect.mjs').HostOperationFailure>} PublicEffectReader */
/** @typedef {{app: 'adea' | 'cortana', tag: string, sourceSha: string, publishedAt: string, assets: Asset[], store: Store, readPublic?: PublicReader, readPublicEffect?: PublicEffectReader, log?: (message: string) => void, attempts?: number, wait?: (attempt: number) => Promise<void>}} DailyOptions */
const TAG = /^v(0|[1-9]\d{0,9})\.(0|[1-9]\d{0,9})\.(0|[1-9]\d{0,9})$/
const SHA = /^[0-9a-f]{40}$/
const APPS = { adea: 'Adea', cortana: 'Cortana' }
/** @param {unknown} condition @param {string} message @returns {asserts condition} */
function require(condition, message) {
  if (!condition) throw new Error(message)
}
/** @param {string} a @param {string} b */
function newer(a, b) {
  const x = /** @type {RegExpExecArray} */ (TAG.exec(a)).slice(1).map(Number)
  const y = /** @type {RegExpExecArray} */ (TAG.exec(b)).slice(1).map(Number)
  return x[0] - y[0] || x[1] - y[1] || x[2] - y[2]
}

/** @param {import('./publication-http.mjs').PublicationFetch} [fetchImpl] @param {string} [feed] @returns {PublicEffectReader} */
export function publicFeedEffect(fetchImpl = fetch, feed = FEED) {
  return (path, headers = {}) =>
    withPublicationResponse(
      feed + path,
      { headers: { 'cache-control': 'no-cache', ...headers } },
      (response) =>
        Effect.gen(function* () {
          if (!response.body)
            return { status: response.status, headers: response.headers, bytes: new Uint8Array() }
          const reader = yield* publicationReader(response.body)
          /** @type {Uint8Array[]} */ const chunks = []
          for (;;) {
            const part = yield* hostIo(() => reader.read())
            if (part.done) break
            chunks.push(part.value)
          }
          return {
            status: response.status,
            headers: response.headers,
            bytes: new Uint8Array(Buffer.concat(chunks)),
          }
        }),
      { timeoutMs: 60_000, fetchImpl }
    )
}
/** @param {import('./publication-http.mjs').PublicationFetch} [fetchImpl] @param {string} [feed] @returns {PublicReader} */
export function publicFeed(fetchImpl, feed) {
  const read = publicFeedEffect(fetchImpl, feed)
  return (path, headers) => runHostOperation(read(path, headers))
}

/** @param {DailyOptions} options */
export function advanceGithubDailyEffect(options) {
  const {
    app,
    tag,
    sourceSha,
    publishedAt,
    assets,
    store,
    log = console.log,
    attempts = 5,
    wait,
  } = options
  const readPublic =
    options.readPublicEffect ??
    ((path, headers) =>
      hostIo(() => /** @type {PublicReader} */ (options.readPublic)(path, headers)))
  // The S3 API does not expose abort; wait for each in-flight operation before interruption returns.
  const read = (/** @type {string} */ key) => hostNative(() => store.read(key))
  const write = (/** @type {string} */ key, /** @type {string} */ text) =>
    hostNative(() => store.write(key, text))
  return Effect.gen(function* () {
    const document = yield* hostSync(() => {
      require(Object.hasOwn(APPS, app), 'Unknown desktop app')
      require(SHA.test(sourceSha ?? ''), 'Invalid source commit')
      return releaseDocument({ tag, publishedAt, assets })
    })
    const rows = /** @type {Asset[]} */ (JSON.parse(document).assets)
    const releaseKey = `${app}/${tag}/release.json`
    const existing = yield* read(releaseKey)
    if (existing === null) yield* write(releaseKey, document)
    else
      yield* hostSync(() => {
        const prior = JSON.parse(existing)
        require(releaseDocument({ tag, publishedAt: prior.publishedAt, assets }) ===
          existing, `${releaseKey} already exists with other assets`)
      })
    const published = yield* read(releaseKey)
    yield* hostSync(() => require(published !== null, `${releaseKey} did not read back`))
    const publishedText = /** @type {string} */ (published)
    const ledgerKey = `${app}/index.json`
    const currentLedger = yield* read(ledgerKey)
    const ledger = yield* hostSync(() =>
      ledgerDocument(currentLedger, {
        app,
        tag,
        sourceSha,
        publishedAt: JSON.parse(publishedText).publishedAt,
      })
    )
    if (ledger !== null) yield* write(ledgerKey, ledger)
    /** @type {Array<() => Effect.Effect<boolean, import('./operation-effect.mjs').HostOperationFailure>>} */
    const checks = [
      () =>
        Effect.gen(function* () {
          const { status, bytes } = yield* readPublic(`${app}/${tag}/release.json`)
          return yield* hostSync(() => {
            const served = status === 200 ? JSON.parse(new TextDecoder().decode(bytes)) : null
            const expected = /** @type {Asset[]} */ (JSON.parse(publishedText).assets)
            if (
              served?.tag !== tag ||
              !Array.isArray(served.assets) ||
              served.assets.length !== expected.length
            )
              return false
            const byName = new Map(
              served.assets.map((/** @type {Asset} */ row) => [row?.name, row])
            )
            return expected.every((row) => {
              const value = /** @type {Asset | undefined} */ (byName.get(row.name))
              return value?.size === row.size && value?.sha256 === row.sha256
            })
          })
        }),
    ]
    for (const row of rows.filter(({ name }) => /^daily-[a-z0-9-]+\.json$/.test(name)))
      checks.push(() =>
        Effect.gen(function* () {
          const { status, bytes } = yield* readPublic(`${app}/${tag}/${row.name}`)
          return (
            status === 200 &&
            bytes.length === row.size &&
            createHash('sha256').update(bytes).digest('hex') === row.sha256
          )
        })
      )
    for (const row of rows.filter(
      ({ name }) => name.startsWith(`${APPS[app]}-${tag}-`) && name.endsWith('.tar.zst')
    ))
      checks.push(() =>
        Effect.gen(function* () {
          const { status, headers } = yield* readPublic(`${app}/${tag}/${row.name}`, {
            range: 'bytes=0-0',
          })
          return status === 206 && headers.get('content-range') === `bytes 0-0/${row.size}`
        })
      )
    yield* hostSync(() =>
      require(checks.length > 1, `${tag} has no Daily updater descriptors to verify`)
    )
    for (const check of checks) {
      let passed = false
      for (let attempt = 0; attempt < attempts && !passed; attempt++) {
        if (attempt) yield* wait ? hostNative(() => wait(attempt)) : Effect.sleep(5000 * attempt)
        passed = yield* check().pipe(Effect.catch(() => Effect.succeed(false)))
      }
      yield* hostSync(() =>
        require(passed, `adea.dev does not serve the published ${tag} assets yet; Daily not moved`)
      )
    }
    return yield* Effect.gen(function* () {
      const channelKey = `${app}/channels/daily.json`
      const current = yield* read(channelKey)
      const currentTag = yield* hostSync(() => (current === null ? null : JSON.parse(current)?.tag))
      if (currentTag && TAG.test(currentTag) && newer(currentTag, tag) > 0) {
        yield* hostSync(() => log(`Daily stays on ${currentTag}: it is newer than ${tag}`))
        return { advanced: false, daily: /** @type {string} */ (currentTag) }
      }
      if (current !== publishedText) yield* write(channelKey, publishedText)
      const readback = yield* read(channelKey)
      yield* hostSync(() => require(readback === publishedText, `${channelKey} did not read back`))
      yield* hostSync(() => log(`Daily now points to ${app} ${tag}`))
      return { advanced: true, daily: tag }
    }).pipe(Effect.uninterruptible)
  })
}
/** @param {DailyOptions} options */
export function advanceGithubDaily(options) {
  return runHostOperation(advanceGithubDailyEffect(options))
}
