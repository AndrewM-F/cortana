import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import {
  provisionPairedHutch,
  retryingDownload,
  transientDownloadFailure,
} from './provision-electrobun-hutch.mjs'

const failure = (message, code) => Object.assign(new Error(message), code ? { code } : {})

test('only timeouts, dropped connections and retryable HTTP statuses are transient', () => {
  for (const error of [
    failure('Hutch artifact index timed out'),
    failure('Hutch installer timed out'),
    failure('macos-x64 Hutch archive returned HTTP 503'),
    failure('Hutch artifact index returned HTTP 429'),
    failure('socket hang up', 'ECONNRESET'),
    failure('getaddrinfo EAI_AGAIN github.com', 'EAI_AGAIN'),
  ])
    assert.equal(transientDownloadFailure(error), true, error.message)
  for (const error of [
    failure('Hutch artifact index returned HTTP 404'),
    failure('macos-x64 Hutch archive exceeded its size limit'),
    failure('too many download redirects'),
    failure('downloaded Hutch archive SHA-256 does not match the release index'),
  ])
    assert.equal(transientDownloadFailure(error), false, error.message)
})

test('retries a transient failure with backoff and returns the first good response', async () => {
  const waits = []
  const calls = []
  const responses = [failure('Hutch artifact index timed out'), failure('x', 'ECONNRESET')]
  const download = async (url, options) => {
    calls.push([url, options])
    const next = responses.shift()
    if (next) throw next
    return Buffer.from('index')
  }
  const fetch = retryingDownload(download, {
    delays: [1, 2, 3],
    wait: async (ms) => waits.push(ms),
    log: () => {},
  })
  const options = { label: 'Hutch artifact index', maxBytes: 10 }
  assert.deepEqual(await fetch('https://example.test/i.json', options), Buffer.from('index'))
  assert.deepEqual(waits, [1, 2])
  assert.equal(calls.length, 3)
  assert.ok(calls.every(([url, seen]) => url === 'https://example.test/i.json' && seen === options))
})

test('gives up after the last delay and never retries a permanent failure', async () => {
  let calls = 0
  const always = (error) => async () => {
    calls += 1
    throw error
  }
  const quiet = { delays: [1, 1], wait: async () => {}, log: () => {} }
  await assert.rejects(
    retryingDownload(always(failure('Hutch installer timed out')), quiet)('https://x.test'),
    /timed out/
  )
  assert.equal(calls, 3)
  calls = 0
  await assert.rejects(
    retryingDownload(always(failure('a returned HTTP 404')), quiet)('https://x.test'),
    /HTTP 404/
  )
  assert.equal(calls, 1)
})

function fakeResolver({ cached, resolved = cached }) {
  const seen = {}
  return {
    seen,
    PAIRED_HUTCH_VERSION: '0.31.0',
    ELECTROBUN_VERSION: '2.0.8',
    download: async () => Buffer.alloc(0),
    hutchPlatformKey: (platform, arch) => (platform === 'darwin' ? `macos-${arch}` : null),
    downloadedHutchRoot: (_env, _platform, home, key) =>
      `${home}/.hutch/npm/electrobun/2.0.8/${key}`,
    resolveHutchBinary: async (options) => {
      Object.assign(seen, options)
      return resolved
    },
    validateCachedHutch: (root, key, platform, version, manifest, host) => {
      seen.validated = [root, key, platform, version, manifest, host]
      return cached
    },
  }
}

test('provisions through Electrobun with retries and refuses the unpinned global installer', async () => {
  const binary = '/Users/runner/.hutch/npm/electrobun/2.0.8/macos-x64/bin/hutch'
  const resolver = fakeResolver({ cached: binary })
  const result = await provisionPairedHutch('/app', {
    environment: {},
    platform: 'darwin',
    arch: 'x64',
    userHome: '/Users/runner',
    resolver,
  })
  assert.deepEqual(result, { binary, version: '0.31.0', electrobun: '2.0.8' })
  assert.equal(typeof resolver.seen.download, 'function')
  assert.notEqual(resolver.seen.download, resolver.download)
  await assert.rejects(resolver.seen.installHutch(), /unpinned global Hutch installer/)
  assert.deepEqual(resolver.seen.validated, [
    '/Users/runner/.hutch/npm/electrobun/2.0.8/macos-x64',
    'macos-x64',
    'darwin',
    '0.31.0',
    true,
    'darwin',
  ])
})

test('fails unless the resolved Hutch is the cached paired release', async () => {
  const options = { environment: {}, platform: 'darwin', arch: 'arm64', userHome: '/h' }
  await assert.rejects(
    provisionPairedHutch('/app', {
      ...options,
      resolver: fakeResolver({ cached: null, resolved: '/h/.hutch/bin/hutch' }),
    }),
    /not in Electrobun's cache/
  )
  await assert.rejects(
    provisionPairedHutch('/app', {
      ...options,
      resolver: fakeResolver({ cached: '/a/hutch', resolved: '/h/.hutch/bin/hutch' }),
    }),
    /not in Electrobun's cache/
  )
  await assert.rejects(
    provisionPairedHutch('/app', { ...options, platform: 'freebsd', resolver: fakeResolver({}) }),
    /no paired Hutch for freebsd-arm64/
  )
})

test('the hosted build caches the paired Hutch before the Electrobun build', () => {
  const source = readFileSync(
    new URL('../../tools/host/hosted-desktop-build.mjs', import.meta.url),
    'utf8'
  )
  const provision = source.indexOf("'scripts/release/provision-electrobun-hutch.mjs'")
  const build = source.indexOf("hostedDesktopStepEffect(['bun', 'run', 'build:release']")
  assert.ok(provision > 0 && provision < build)
  assert.match(
    source,
    /hostedDesktopStepEffect\(\s*\['node', join\(root, 'scripts\/release\/provision-electrobun-hutch\.mjs'\), appRoot\]/
  )
})
