import { createHash } from 'node:crypto'
import { Effect } from 'effect'
import { FEED, ledgerDocument, releaseDocument } from '../../scripts/release/github-daily-feed.ts'
import { hostIo, hostNative, hostSync, runHostOperation } from './operation-effect.ts'
import { publicationReader, withPublicationResponse } from './publication-http.ts'
import type { HostOperationFailure } from './operation-effect.ts'
import type { PublicationFetch } from './publication-http.ts'

type Asset = { name: string; size: number; sha256: string }
type PublicResult = { status: number; headers: Headers; bytes: Uint8Array }
type Store = {
  read(key: string): Promise<string | null>
  write(key: string, text: string): Promise<void>
}
type PublicReader = (path: string, headers?: Record<string, string>) => Promise<PublicResult>
type PublicEffectReader = (
  path: string,
  headers?: Record<string, string>
) => Effect.Effect<PublicResult, HostOperationFailure>
type DailyOptions = {
  app: 'adea' | 'cortana'
  tag: string
  sourceSha: string
  publishedAt: string
  assets: Asset[]
  store: Store
  readPublic?: PublicReader
  readPublicEffect?: PublicEffectReader
  log?: (message: string) => void
  attempts?: number
  wait?: (attempt: number) => Promise<void>
}
const TAG = /^v(0|[1-9]\d{0,9})\.(0|[1-9]\d{0,9})\.(0|[1-9]\d{0,9})$/
const SHA = /^[0-9a-f]{40}$/
const APPS = { adea: 'Adea', cortana: 'Cortana' }
function require(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message)
}
function newer(a: string, b: string) {
  const x = (TAG.exec(a) as RegExpExecArray).slice(1).map(Number)
  const y = (TAG.exec(b) as RegExpExecArray).slice(1).map(Number)
  return x[0] - y[0] || x[1] - y[1] || x[2] - y[2]
}

export function publicFeedEffect(
  fetchImpl: PublicationFetch = fetch,
  feed: string = FEED
): PublicEffectReader {
  return (path, headers = {}) =>
    withPublicationResponse(
      feed + path,
      { headers: { 'cache-control': 'no-cache', ...headers } },
      (response) =>
        Effect.gen(function* () {
          if (!response.body)
            return { status: response.status, headers: response.headers, bytes: new Uint8Array() }
          const reader = yield* publicationReader(response.body)
          const chunks: Uint8Array[] = []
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
export function publicFeed(fetchImpl?: PublicationFetch, feed?: string): PublicReader {
  const read = publicFeedEffect(fetchImpl, feed)
  return (path, headers) => runHostOperation(read(path, headers))
}

export function advanceGithubDailyEffect(options: DailyOptions) {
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
    ((path, headers) => hostIo(() => (options.readPublic as PublicReader)(path, headers)))
  // The S3 API does not expose abort; wait for each in-flight operation before interruption returns.
  const read = (key: string) => hostNative(() => store.read(key))
  const write = (key: string, text: string) => hostNative(() => store.write(key, text))
  return Effect.gen(function* () {
    const document = yield* hostSync(() => {
      require(Object.hasOwn(APPS, app), 'Unknown desktop app')
      require(SHA.test(sourceSha ?? ''), 'Invalid source commit')
      return releaseDocument({ tag, publishedAt, assets })
    })
    const rows = JSON.parse(document).assets as Asset[]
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
    const publishedText = published as string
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
    const checks: Array<() => Effect.Effect<boolean, HostOperationFailure>> = [
      () =>
        Effect.gen(function* () {
          const { status, bytes } = yield* readPublic(`${app}/${tag}/release.json`)
          return yield* hostSync(() => {
            const served = status === 200 ? JSON.parse(new TextDecoder().decode(bytes)) : null
            const expected = JSON.parse(publishedText).assets as Asset[]
            if (
              served?.tag !== tag ||
              !Array.isArray(served.assets) ||
              served.assets.length !== expected.length
            )
              return false
            const byName = new Map(served.assets.map((row: Asset) => [row?.name, row]))
            return expected.every((row) => {
              const value = byName.get(row.name) as Asset | undefined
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
        return { advanced: false, daily: currentTag as string }
      }
      if (current !== publishedText) yield* write(channelKey, publishedText)
      const readback = yield* read(channelKey)
      yield* hostSync(() => require(readback === publishedText, `${channelKey} did not read back`))
      yield* hostSync(() => log(`Daily now points to ${app} ${tag}`))
      return { advanced: true, daily: tag }
    }).pipe(Effect.uninterruptible)
  })
}
export function advanceGithubDaily(options: DailyOptions) {
  return runHostOperation(advanceGithubDailyEffect(options))
}
