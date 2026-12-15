import { createHash } from 'node:crypto'
import {
  existsSync,
  mkdtempSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  statSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, expect, test } from 'bun:test'
import {
  selectPythonBootstrap,
  copyPythonBootstrapResource,
  ensurePythonBootstrapArchive,
} from './runtime-bootstrap-resource.mjs'

const roots = []
afterEach(() => {
  for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true })
})
const bytes = Buffer.from('synthetic archive bytes; never extract or execute')

test('downloads once and verifies cached archives before reuse', async () => {
  const { root } = fixture()
  let requests = 0
  const options = {
    platform: 'darwin',
    arch: 'arm64',
    fetchArchive: async () => {
      requests++
      return new Response(bytes)
    },
  }
  const archive = await ensurePythonBootstrapArchive(root, options)
  expect(readFileSync(archive)).toEqual(bytes)
  expect(await ensurePythonBootstrapArchive(root, options)).toBe(archive)
  expect(requests).toBe(1)
  writeFileSync(archive, Buffer.alloc(bytes.length, 65))
  await expect(ensurePythonBootstrapArchive(root, options)).rejects.toThrow('checksum')
  expect(requests).toBe(1)
})

test('rejects corrupt downloads and redirects outside the publisher asset hosts', async () => {
  const { root } = fixture()
  const options = { platform: 'darwin', arch: 'arm64' }
  await expect(
    ensurePythonBootstrapArchive(root, {
      ...options,
      fetchArchive: async () => new Response(Buffer.alloc(bytes.length, 65)),
    })
  ).rejects.toThrow('checksum')
  await expect(
    ensurePythonBootstrapArchive(root, {
      ...options,
      fetchArchive: async () =>
        new Response(null, {
          status: 302,
          headers: { location: 'https://example.invalid/archive' },
        }),
    })
  ).rejects.toThrow('redirect')
  let calls = 0
  const archive = await ensurePythonBootstrapArchive(root, {
    ...options,
    fetchArchive: async () => {
      calls++
      return calls === 1
        ? new Response(null, {
            status: 302,
            headers: { location: 'https://release-assets.githubusercontent.com/synthetic' },
          })
        : new Response(bytes)
    },
  })
  expect(readFileSync(archive)).toEqual(bytes)
  expect(calls).toBe(2)
})

test('failed, truncated, oversized and looping downloads leave no cache entry or partial file', async () => {
  const { root } = fixture()
  const options = { platform: 'darwin', arch: 'arm64' }
  for (const fetchArchive of [
    async () => new Response(bytes.subarray(1)),
    async () => new Response(Buffer.concat([bytes, bytes])),
    async () => new Response(null, { status: 503 }),
    async () =>
      new Response(null, { status: 302, headers: { location: 'https://github.com/loop' } }),
    async () => {
      throw new Error('synthetic transport failure')
    },
  ]) {
    await expect(ensurePythonBootstrapArchive(root, { ...options, fetchArchive })).rejects.toThrow()
    expect(
      readdirSync(join(root, 'apps/desktop-electrobun/build/runtime-bootstrap-cache'))
    ).toEqual([])
  }
})

test('an already canceled download never requests an archive or creates a cache', async () => {
  const { root } = fixture()
  const controller = new AbortController()
  controller.abort()
  let requests = 0
  await expect(
    ensurePythonBootstrapArchive(root, {
      platform: 'darwin',
      arch: 'arm64',
      signal: controller.signal,
      fetchArchive: async () => {
        requests++
        return new Response(bytes)
      },
    })
  ).rejects.toThrow('interrupted')
  expect(requests).toBe(0)
  expect(existsSync(join(root, 'apps/desktop-electrobun/build/runtime-bootstrap-cache'))).toBe(
    false
  )
})

test('canceling a pending fetch removes its temporary file and closes a late response', async () => {
  const { root } = fixture()
  const controller = new AbortController()
  const started = Promise.withResolvers()
  const response = Promise.withResolvers()
  const canceled = Promise.withResolvers()
  let requestSignal
  const download = ensurePythonBootstrapArchive(root, {
    platform: 'darwin',
    arch: 'arm64',
    signal: controller.signal,
    fetchArchive: (_url, options) => {
      requestSignal = options.signal
      started.resolve()
      return response.promise
    },
  })
  await started.promise
  controller.abort()
  await expect(download).rejects.toThrow('interrupted')
  expect(requestSignal.aborted).toBe(true)
  expect(readdirSync(join(root, 'apps/desktop-electrobun/build/runtime-bootstrap-cache'))).toEqual(
    []
  )
  response.resolve(new Response(new ReadableStream({ cancel: () => canceled.resolve() })))
  await canceled.promise
  expect(readdirSync(join(root, 'apps/desktop-electrobun/build/runtime-bootstrap-cache'))).toEqual(
    []
  )
})

test('canceling a stalled archive read releases local ownership even when stream cancellation stalls', async () => {
  const { root } = fixture()
  const controller = new AbortController()
  const reading = Promise.withResolvers()
  const canceled = Promise.withResolvers()
  let requestSignal
  const download = ensurePythonBootstrapArchive(root, {
    platform: 'darwin',
    arch: 'arm64',
    signal: controller.signal,
    fetchArchive: async (_url, options) => {
      requestSignal = options.signal
      return new Response(
        new ReadableStream({
          start: (stream) => stream.enqueue(bytes.subarray(0, 4)),
          pull: () => {
            reading.resolve()
            return new Promise(() => {})
          },
          cancel: () => {
            canceled.resolve()
            return new Promise(() => {})
          },
        })
      )
    },
  })
  await reading.promise
  controller.abort()
  await expect(download).rejects.toThrow('interrupted')
  await canceled.promise
  expect(requestSignal.aborted).toBe(true)
  expect(readdirSync(join(root, 'apps/desktop-electrobun/build/runtime-bootstrap-cache'))).toEqual(
    []
  )
})

function fixture() {
  const root = mkdtempSync(join(tmpdir(), 'cortana-bootstrap-resource-'))
  roots.push(root)
  const profiles = join(root, 'packaging/runtimes/python')
  mkdirSync(profiles, { recursive: true })
  const platforms = {
    'macos-aarch64': 'aarch64-apple-darwin',
    'macos-x86_64': 'x86_64-apple-darwin',
    'linux-aarch64': 'aarch64-unknown-linux-gnu',
    'linux-x86_64': 'x86_64-unknown-linux-gnu',
    'windows-x86_64': 'x86_64-pc-windows-msvc',
  }
  const manifest = {
    contract_version: 'cortana.python-runtime-distributions.v1',
    python: {
      version: '3.11.18+20261110',
      publisher: 'astral-sh/python-build-standalone',
      release_url: 'https://github.com/astral-sh/python-build-standalone/releases/tag/20261110',
      distributions: Object.fromEntries(
        Object.entries(platforms).map(([key, triple]) => {
          const name = `cpython-3.11.18+20261110-${triple}-install_only.tar.gz`
          return [
            key,
            {
              name,
              url: `https://github.com/astral-sh/python-build-standalone/releases/download/20261110/${name.replace('+', '%2B')}`,
              size_bytes: bytes.length,
              sha256: createHash('sha256').update(bytes).digest('hex'),
            },
          ]
        })
      ),
    },
  }
  writeFileSync(join(profiles, 'distributions-v1.json'), JSON.stringify(manifest))
  const archive = join(root, 'verified-input.tar.gz')
  writeFileSync(archive, bytes)
  const staging = join(root, 'staging')
  mkdirSync(staging)
  return { root, manifest, archive, staging }
}

test('selects exactly the published native Desktop target', () => {
  const { manifest } = fixture()
  for (const [platform, arch, expected] of [
    ['darwin', 'arm64', 'macos-aarch64'],
    ['darwin', 'x64', 'macos-x86_64'],
    ['linux', 'arm64', 'linux-aarch64'],
    ['linux', 'x64', 'linux-x86_64'],
    ['win32', 'x64', 'windows-x86_64'],
  ])
    expect(selectPythonBootstrap(manifest, platform, arch).platform).toBe(expected)
  for (const [platform, arch] of [
    ['darwin', 'ia32'],
    ['linux', 'ia32'],
    ['win32', 'arm64'],
  ]) {
    expect(() => selectPythonBootstrap(manifest, platform, arch)).toThrow('unavailable')
  }
})

test('uses the reviewed upstream Python archives for Intel Mac and Linux ARM64', () => {
  const manifest = JSON.parse(
    readFileSync(
      new URL('../../packaging/runtimes/python/distributions-v1.json', import.meta.url),
      'utf8'
    )
  )
  expect(selectPythonBootstrap(manifest, 'darwin', 'x64').archive).toMatchObject({
    name: 'cpython-3.11.18+20261110-x86_64-apple-darwin-install_only.tar.gz',
    size_bytes: 27_011_510,
    sha256: '9ff3ea8df9037e692939a3f2348f5fd760239ab8eb9d0d2d11d099457dda63a0',
  })
  expect(selectPythonBootstrap(manifest, 'linux', 'arm64').archive).toMatchObject({
    name: 'cpython-3.11.18+20261110-aarch64-unknown-linux-gnu-install_only.tar.gz',
    size_bytes: 49_469_868,
    sha256: '623a370be4489d8c35c7a274be02f3007a030618cda29025780beb416c6c8861',
  })
})

test('publisher, release, host archive and checksum metadata are validated', () => {
  const { manifest } = fixture()
  for (const alter of [
    (x) => {
      x.contract_version = 'unknown'
    },
    (x) => {
      x.python.publisher = 'untrusted/example'
    },
    (x) => {
      x.python.release_url += '/other'
    },
    (x) => {
      x.python.distributions['macos-aarch64'].url = 'https://example.invalid/archive'
    },
    (x) => {
      x.python.distributions['macos-aarch64'].name = '../escape.tar.gz'
    },
    (x) => {
      x.python.distributions['macos-aarch64'].sha256 = 'invalid'
    },
    (x) => {
      x.python.distributions['macos-aarch64'].size_bytes = 0
    },
  ]) {
    const changed = structuredClone(manifest)
    alter(changed)
    expect(() => selectPythonBootstrap(changed, 'darwin', 'arm64')).toThrow()
  }
})

test('bundles the verified archive and portable metadata without extracting it', () => {
  const { root, archive, staging, manifest } = fixture()
  const result = copyPythonBootstrapResource(root, staging, archive, 'darwin', 'arm64')
  const expected = manifest.python.distributions['macos-aarch64']
  expect(readFileSync(join(staging, 'runtime-bootstrap', expected.name))).toEqual(bytes)
  const metadata = JSON.parse(
    readFileSync(join(staging, 'runtime-bootstrap/manifest.json'), 'utf8')
  )
  expect(metadata.contract_version).toBe('cortana.runtime-bootstrap-resource.v1')
  expect(metadata.platform).toBe('macos-aarch64')
  expect(metadata.archive).toEqual(expected)
  expect(JSON.stringify(metadata)).not.toContain(root)
  expect(result.archive).toBe(join('runtime-bootstrap', expected.name))
})

test('a wrong hash, wrong size or symlink never becomes a bootstrap resource', () => {
  for (const kind of ['hash', 'size', 'symlink']) {
    const { root, archive, staging } = fixture()
    let input = archive
    if (kind === 'hash') writeFileSync(archive, Buffer.alloc(bytes.length, 65))
    if (kind === 'size') writeFileSync(archive, 'short')
    if (kind === 'symlink') {
      input = join(root, 'linked.tar.gz')
      symlinkSync(archive, input)
    }
    expect(() => copyPythonBootstrapResource(root, staging, input, 'darwin', 'arm64')).toThrow()
    expect(() => readFileSync(join(staging, 'runtime-bootstrap/manifest.json'))).toThrow()
  }
})

test('bundled archive resources are readable by application users on Unix', () => {
  const { root, archive, staging, manifest } = fixture()
  copyPythonBootstrapResource(root, staging, archive, 'darwin', 'arm64')
  if (process.platform !== 'win32') {
    const directory = join(staging, 'runtime-bootstrap')
    expect(statSync(directory).mode & 0o777).toBe(0o755)
    expect(
      statSync(join(directory, manifest.python.distributions['macos-aarch64'].name)).mode & 0o777
    ).toBe(0o644)
    expect(statSync(join(directory, 'manifest.json')).mode & 0o777).toBe(0o644)
  }
})
