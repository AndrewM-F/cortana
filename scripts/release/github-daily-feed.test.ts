import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { test } from 'bun:test'
import {
  advanceGithubDaily,
  ledgerDocument,
  publicFeed,
  r2Store,
  releaseDocument,
} from './github-daily-feed.ts'
import { advanceGithubDailyEffect, publicFeedEffect } from '../../tools/host/github-daily-feed.ts'
import { runHostOperation } from '../../tools/host/operation-effect.ts'

const sha = (text) => createHash('sha256').update(text).digest('hex')
const descriptor = '{"signed":"daily"}'
const tag = 'v0.96.0'
const source = 'a'.repeat(40)
const archive = { name: `Cortana-${tag}-linux-x64.tar.zst`, size: 1234, sha256: 'b'.repeat(64) }
const assets = [
  archive,
  { name: 'daily-linux-x64.json', size: descriptor.length, sha256: sha(descriptor) },
  { name: `Cortana-${tag}-linux-x64.AppImage`, size: 99, sha256: 'c'.repeat(64) },
]
const at = '2026-12-15T08:40:00.000Z'

function memoryStore(objects = {}) {
  const writes = []
  return {
    objects,
    writes,
    async read(key) {
      return Object.hasOwn(objects, key) ? objects[key] : null
    },
    async write(key, text) {
      writes.push(key)
      objects[key] = text
    },
  }
}

// A public feed that serves what the store holds, as the site does after deployment.
function publicFrom(store, { stale = false } = {}) {
  const reads = []
  const read = async (path, headers = {}) => {
    reads.push(path)
    if (path.endsWith('/release.json')) {
      const text = store.objects[path]
      return text && !stale
        ? { status: 200, headers: new Headers(), bytes: new TextEncoder().encode(text) }
        : { status: 404, headers: new Headers(), bytes: new Uint8Array() }
    }
    if (stale) return { status: 404, headers: new Headers(), bytes: new Uint8Array() }
    if (path.endsWith('daily-linux-x64.json'))
      return { status: 200, headers: new Headers(), bytes: new TextEncoder().encode(descriptor) }
    if (path.endsWith('.tar.zst') && headers.range === 'bytes=0-0')
      return {
        status: 206,
        headers: new Headers({ 'content-range': `bytes 0-0/${archive.size}` }),
        bytes: new Uint8Array(1),
      }
    return { status: 404, headers: new Headers(), bytes: new Uint8Array() }
  }
  read.reads = reads
  return read
}

const run = (store, readPublic, extra = {}) =>
  advanceGithubDaily({
    app: 'cortana',
    tag,
    sourceSha: source,
    publishedAt: at,
    assets,
    store,
    readPublic,
    log: () => {},
    attempts: 2,
    wait: async () => {},
    ...extra,
  })

test('writes release.json and the ledger, verifies them publicly, and moves Daily last', async () => {
  const store = memoryStore({
    'cortana/channels/daily.json': releaseDocument({ tag: 'v0.92.1', publishedAt: at, assets }),
  })
  const readPublic = publicFrom(store)
  assert.deepEqual(await run(store, readPublic), { advanced: true, daily: tag })
  assert.deepEqual(store.writes, [
    `cortana/${tag}/release.json`,
    'cortana/index.json',
    'cortana/channels/daily.json',
  ])
  assert.equal(
    store.objects['cortana/channels/daily.json'],
    store.objects[`cortana/${tag}/release.json`]
  )
  const pointer = JSON.parse(store.objects['cortana/channels/daily.json'])
  assert.equal(pointer.tag, tag)
  assert.equal(pointer.channel, 'daily')
  assert.deepEqual(
    pointer.assets.map(({ name }) => name),
    assets.map(({ name }) => name).toSorted()
  )
  assert.deepEqual(readPublic.reads, [
    `cortana/${tag}/release.json`,
    `cortana/${tag}/daily-linux-x64.json`,
    `cortana/${tag}/${archive.name}`,
  ])
  // A rerun changes nothing.
  store.writes.length = 0
  assert.deepEqual(await run(store, publicFrom(store), { publishedAt: '2026-12-16T00:00:00Z' }), {
    advanced: true,
    daily: tag,
  })
  assert.deepEqual(store.writes, [])
})

test('retries after a lost metadata write response using the same GitHub publication time', async () => {
  const key = 'cortana/channels/daily.json'
  const previous = releaseDocument({ tag: 'v0.92.1', publishedAt: at, assets })
  const store = memoryStore({ [key]: previous })
  const write = store.write
  let failed = false
  store.write = async (name, bytes) => {
    await write(name, bytes)
    if (!failed && name === `cortana/${tag}/release.json`) {
      failed = true
      throw new Error('lost write response')
    }
  }

  const publishedAt = '2026-12-15T11:54:17Z'
  await assert.rejects(run(store, publicFrom(store), { publishedAt }), /lost write response/)
  assert.equal(store.objects[key], previous)
  const metadata = store.objects[`cortana/${tag}/release.json`]
  assert.equal(Date.parse(JSON.parse(metadata).publishedAt), Date.parse(publishedAt))
  store.writes.length = 0

  assert.deepEqual(await run(store, publicFrom(store), { publishedAt }), {
    advanced: true,
    daily: tag,
  })
  assert.deepEqual(store.writes, ['cortana/index.json', key])
  assert.equal(store.objects[key], metadata)
})

test('keeps the previous pointer when adea.dev does not serve the new assets', async () => {
  const previous = releaseDocument({ tag: 'v0.92.1', publishedAt: at, assets })
  const store = memoryStore({ 'cortana/channels/daily.json': previous })
  await assert.rejects(run(store, publicFrom(store, { stale: true })), /Daily not moved/)
  assert.equal(store.objects['cortana/channels/daily.json'], previous)
})

test('refuses a tampered descriptor and an existing release.json with other assets', async () => {
  const store = memoryStore()
  const tampered = async (path, headers) =>
    path.endsWith('daily-linux-x64.json')
      ? { status: 200, headers: new Headers(), bytes: new TextEncoder().encode('{"x":1}') }
      : publicFrom(store)(path, headers)
  await assert.rejects(run(store, tampered), /Daily not moved/)
  assert.equal(store.objects['cortana/channels/daily.json'], undefined)
  const other = memoryStore({
    [`cortana/${tag}/release.json`]: releaseDocument({ tag, publishedAt: at, assets: [archive] }),
  })
  await assert.rejects(run(other, publicFrom(other)), /already exists with other assets/)
  assert.deepEqual(other.writes, [])
})

test('never moves Daily back to an older tag', async () => {
  const newer = releaseDocument({ tag: 'v0.97.0', publishedAt: at, assets })
  const store = memoryStore({ 'cortana/channels/daily.json': newer })
  assert.deepEqual(await run(store, publicFrom(store)), { advanced: false, daily: 'v0.97.0' })
  assert.equal(store.objects['cortana/channels/daily.json'], newer)
})

test('rows and ledger are validated', () => {
  assert.throws(
    () => releaseDocument({ tag, publishedAt: at, assets: [archive, archive] }),
    /Duplicate/
  )
  assert.throws(
    () => releaseDocument({ tag, publishedAt: at, assets: [{ ...archive, name: '../x' }] }),
    /Invalid release asset/
  )
  assert.throws(() => releaseDocument({ tag: 'v1.0', publishedAt: at, assets }), /tag/)
  const ledger = ledgerDocument(
    JSON.stringify({
      schema: 1,
      app: 'cortana',
      releases: [{ tag: 'v0.92.1', sourceSha: 'e'.repeat(40) }],
    }),
    { app: 'cortana', tag, sourceSha: source, publishedAt: at }
  )
  assert.deepEqual(
    JSON.parse(ledger).releases.map(({ tag: listed }) => listed),
    [tag, 'v0.92.1']
  )
  assert.equal(
    ledgerDocument(ledger, { app: 'cortana', tag, sourceSha: source, publishedAt: at }),
    null
  )
  assert.throws(
    () =>
      ledgerDocument(ledger, { app: 'cortana', tag, sourceSha: 'f'.repeat(40), publishedAt: at }),
    /another commit/
  )
})

test('the R2 store needs all three protected credentials', () => {
  assert.throws(() => r2Store({}), /Missing protected R2/)
  const made = []
  function Client(options) {
    made.push(options)
  }
  r2Store(
    {
      CLOUDFLARE_ACCOUNT_ID: '0'.repeat(32),
      R2_ACCESS_KEY_ID: 'id',
      R2_SECRET_ACCESS_KEY: 'secret',
    },
    Client
  )
  assert.equal(made[0].bucket, 'adea-releases')
  assert.equal(made[0].endpoint, `https://${'0'.repeat(32)}.r2.cloudflarestorage.com`)
})

test('the public reader asks adea.dev without following redirects', async () => {
  const seen = []
  const read = publicFeed(async (url, init) => {
    seen.push([url, init.redirect, init.headers.range])
    return new Response('{}', { status: 200 })
  })
  const { status } = await read('cortana/v0.96.0/release.json', { range: 'bytes=0-0' })
  assert.equal(status, 200)
  assert.deepEqual(seen, [
    ['https://adea.dev/releases/cortana/v0.96.0/release.json', 'error', 'bytes=0-0'],
  ])
})

test('interrupting a blocked public read aborts it without moving Daily', async () => {
  const store = memoryStore()
  const started = Promise.withResolvers()
  let aborted = false
  const readPublicEffect = publicFeedEffect(
    (_url, init) =>
      new Promise((_resolve, reject) => {
        started.resolve()
        init.signal.addEventListener(
          'abort',
          () => {
            aborted = true
            reject(new Error('aborted'))
          },
          { once: true }
        )
      })
  )
  const controller = new AbortController()
  const running = runHostOperation(
    advanceGithubDailyEffect({
      app: 'cortana',
      tag,
      sourceSha: source,
      publishedAt: at,
      assets,
      store,
      readPublicEffect,
    }),
    { signal: controller.signal }
  )
  await started.promise
  controller.abort()
  await assert.rejects(running)
  assert.equal(aborted, true)
  assert.equal(store.objects['cortana/channels/daily.json'], undefined)
})

test('interruption waits for an in-flight store write before returning', async () => {
  const started = Promise.withResolvers()
  const finish = Promise.withResolvers()
  let settled = false
  const store = {
    async read() {
      return null
    },
    async write() {
      started.resolve()
      await finish.promise
      settled = true
    },
  }
  const controller = new AbortController()
  const running = runHostOperation(
    advanceGithubDailyEffect({
      app: 'cortana',
      tag,
      sourceSha: source,
      publishedAt: at,
      assets,
      store,
      readPublicEffect: publicFeedEffect(),
    }),
    { signal: controller.signal }
  )
  await started.promise
  let returned = false
  void running.then(
    () => (returned = true),
    () => (returned = true)
  )
  controller.abort()
  await new Promise((resolve) => setImmediate(resolve))
  assert.equal(returned, false)
  finish.resolve()
  await assert.rejects(running)
  assert.equal(settled, true)
})

test('interruption during the Daily update waits for its readback', async () => {
  const store = memoryStore()
  const originalWrite = store.write
  const started = Promise.withResolvers()
  const finish = Promise.withResolvers()
  let readBack = false
  const originalRead = store.read
  store.read = async (key) => {
    if (key === 'cortana/channels/daily.json' && store.objects[key]) readBack = true
    return originalRead(key)
  }
  store.write = async (key, text) => {
    if (key === 'cortana/channels/daily.json') {
      started.resolve()
      await finish.promise
    }
    return originalWrite(key, text)
  }
  const controller = new AbortController()
  const running = runHostOperation(
    advanceGithubDailyEffect({
      app: 'cortana',
      tag,
      sourceSha: source,
      publishedAt: at,
      assets,
      store,
      readPublic: publicFrom(store),
      log: () => {},
      attempts: 1,
    }),
    { signal: controller.signal }
  )
  await started.promise
  controller.abort()
  finish.resolve()
  await running.catch(() => {})
  assert.equal(readBack, true)
  assert.equal(
    store.objects['cortana/channels/daily.json'],
    store.objects[`cortana/${tag}/release.json`]
  )
})
