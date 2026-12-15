import { createHash } from 'node:crypto'
import { spawn } from 'node:child_process'
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  renameSync,
  rmSync,
  symlinkSync,
  statSync,
  watch,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

import { expect, test } from 'bun:test'

import { prepareResources, prepareBundledResources } from './prepare-desktop-resources.mjs'

const PREPARE_SCRIPT = fileURLToPath(new URL('./prepare-desktop-resources.mjs', import.meta.url))

test('the Desktop bundle path obtains and stages the pinned interpreter', async () => {
  const root = makeFixture()
  try {
    const fixture = bootstrapFixture(root)
    const destination = await prepareBundledResources(root, {
      platform: 'darwin',
      arch: 'arm64',
      fetchArchive: async () => new Response(fixture.bytes),
    })
    expect(readFileSync(join(destination, 'runtime-bootstrap', fixture.name))).toEqual(
      fixture.bytes
    )
    expect(readFileSync(join(destination, 'runtime-profiles', 'cpu', 'uv.lock'), 'utf8')).toContain(
      'cpu'
    )
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('canceling Desktop preparation interrupts the download and preserves the installed resources', async () => {
  const root = makeFixture()
  try {
    bootstrapFixture(root)
    const destination = prepareResources(root)
    const original = readFileSync(join(destination, 'src/cortana/connector.py'))
    const controller = new AbortController()
    const reading = Promise.withResolvers()
    const canceled = Promise.withResolvers()
    const preparation = prepareBundledResources(root, {
      platform: 'darwin',
      arch: 'arm64',
      signal: controller.signal,
      fetchArchive: async () =>
        new Response(
          new ReadableStream({
            pull: () => {
              reading.resolve()
              return new Promise(() => {})
            },
            cancel: () => canceled.resolve(),
          })
        ),
    })
    await reading.promise
    controller.abort()
    await expect(preparation).rejects.toThrow('staging interrupted')
    await canceled.promise
    expect(readFileSync(join(destination, 'src/cortana/connector.py'))).toEqual(original)
    const build = join(root, 'apps/desktop-electrobun/build')
    expect(readdirSync(join(build, 'runtime-bootstrap-cache'))).toEqual([])
    expect(readdirSync(build).toSorted()).toEqual(['cortana-connectors', 'runtime-bootstrap-cache'])
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('canceling Desktop preparation while another writer holds the lock leaves that writer intact', async () => {
  const root = makeFixture()
  let watcher
  try {
    const fixture = bootstrapFixture(root)
    const destination = prepareResources(root)
    const lock = `${destination}.lock`
    mkdirSync(lock)
    writeFileSync(join(lock, 'owner'), 'other writer\n')
    const cache = join(root, 'apps/desktop-electrobun/build/runtime-bootstrap-cache')
    mkdirSync(cache)
    const cached = Promise.withResolvers()
    watcher = watch(cache, (_event, name) => {
      if (name?.endsWith('.tar.gz')) cached.resolve()
    })
    const controller = new AbortController()
    const preparation = prepareBundledResources(root, {
      platform: 'darwin',
      arch: 'arm64',
      signal: controller.signal,
      fetchArchive: async () => new Response(fixture.bytes),
    })
    await cached.promise
    controller.abort()
    await expect(preparation).rejects.toThrow('staging interrupted')
    expect(readFileSync(join(lock, 'owner'), 'utf8')).toBe('other writer\n')
    expect(readFileSync(join(destination, 'src/cortana/connector.py'), 'utf8')).toContain('ok')
    expect(readdirSync(join(root, 'apps/desktop-electrobun/build')).toSorted()).toEqual([
      'cortana-connectors',
      'cortana-connectors.lock',
      'runtime-bootstrap-cache',
    ])
  } finally {
    watcher?.close()
    rmSync(root, { recursive: true, force: true })
  }
})

function makeFixture() {
  const root = mkdtempSync(join(tmpdir(), 'cortana-resource-test-'))
  writeFileSync(join(root, 'pyproject.toml'), '[project]\nname = "fixture"\n')
  writeFileSync(join(root, 'README.md'), 'fixture\n')
  writeFileSync(join(root, 'LICENSE'), 'fixture\n')
  writeFileSync(join(root, 'src-placeholder'), 'fixture\n')
  // The helper only needs the source tree and the three copied metadata files.
  const source = join(root, 'src', 'cortana')
  mkdirSync(source, { recursive: true })
  writeFileSync(join(source, 'connector.py'), 'print("ok")\n')
  const profiles = join(root, 'packaging', 'runtimes', 'python')
  mkdirSync(profiles, { recursive: true })
  writeFileSync(join(profiles, 'distributions-v1.json'), '{"fixture":true}\n')
  for (const backend of ['cpu', 'cuda', 'rocm']) {
    mkdirSync(join(profiles, backend))
    writeFileSync(join(profiles, backend, 'pyproject.toml'), `# ${backend} project\n`)
    writeFileSync(join(profiles, backend, 'uv.lock'), `# ${backend} lock\n`)
  }
  return root
}

test('prepares a complete connector tree and leaves no staging directories', () => {
  const root = makeFixture()
  try {
    const destination = prepareResources(root)
    if (process.platform !== 'win32') expect(statSync(destination).mode & 0o777).toBe(0o755)
    expect(readFileSync(join(destination, 'pyproject.toml'), 'utf8')).toContain('fixture')
    expect(readFileSync(join(destination, 'runtime-profiles', 'cpu', 'uv.lock'), 'utf8')).toBe(
      '# cpu lock\n'
    )
    expect(
      readFileSync(join(destination, 'runtime-profiles', 'distributions-v1.json'), 'utf8')
    ).toBe('{"fixture":true}\n')
    expect(readFileSync(join(destination, 'src', 'cortana', 'connector.py'), 'utf8')).toContain(
      'ok'
    )
    // Native Rust memory is the only supported memory engine. Generated
    // connector resources must not resurrect the retired external-memory
    // package or its console entry points.
    expect(existsSync(join(destination, 'src', 'cortana', 'memory'))).toBe(false)
    expect(readFileSync(join(destination, 'pyproject.toml'), 'utf8')).not.toContain(
      'cortana-memory'
    )
    expect(readdirSync(join(root, 'apps', 'desktop-electrobun', 'build'))).toEqual([
      'cortana-connectors',
    ])
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('a missing runtime profile preserves the previous complete resource bundle', () => {
  const root = makeFixture()
  try {
    const destination = prepareResources(root)
    rmSync(join(root, 'packaging', 'runtimes', 'python', 'cuda', 'uv.lock'))
    expect(() => prepareResources(root)).toThrow()
    expect(readFileSync(join(destination, 'runtime-profiles', 'cuda', 'uv.lock'), 'utf8')).toBe(
      '# cuda lock\n'
    )
    expect(readdirSync(join(root, 'apps', 'desktop-electrobun', 'build'))).toEqual([
      'cortana-connectors',
    ])
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('a failed publish and rollback preserve the previous resource tree for recovery', () => {
  const root = makeFixture()
  try {
    const destination = prepareResources(root)
    expect(() =>
      prepareResources(root, {
        renameDirectory: (source, target) => {
          if (source === destination) return renameSync(source, target)
          throw new Error('synthetic publish and rollback failure')
        },
      })
    ).toThrow('rollback failure')
    const parent = join(root, 'apps', 'desktop-electrobun', 'build')
    const backup = readdirSync(parent).find((name) => name.includes('.previous-'))
    expect(backup).toBeTruthy()
    expect(readFileSync(join(parent, backup, 'src/cortana/connector.py'), 'utf8')).toContain('ok')
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('connector source links are rejected before publishing a new resource bundle', () => {
  const root = makeFixture()
  try {
    const destination = prepareResources(root)
    const outside = join(root, 'outside')
    mkdirSync(outside)
    writeFileSync(join(outside, 'escape.py'), 'synthetic outside module\n')
    symlinkSync(
      outside,
      join(root, 'src/cortana/escaped'),
      process.platform === 'win32' ? 'junction' : 'dir'
    )
    expect(() => prepareResources(root)).toThrow('regular files')
    expect(existsSync(join(destination, 'src/cortana/escaped'))).toBe(false)
    expect(readFileSync(join(outside, 'escape.py'), 'utf8')).toContain('outside module')
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

function prepareInChildProcess(root) {
  const script = `import { prepareResources } from ${JSON.stringify(PREPARE_SCRIPT)}; prepareResources(${JSON.stringify(root)})`
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, ['--input-type=module', '-e', script], {
      stdio: ['ignore', 'pipe', 'pipe'],
    })
    let stdout = ''
    let stderr = ''
    child.stdout.on('data', (chunk) => {
      stdout += chunk
    })
    child.stderr.on('data', (chunk) => {
      stderr += chunk
    })
    child.once('error', reject)
    child.once('close', (code) => {
      if (code === 0) {
        resolve(stdout)
      } else {
        reject(new Error(`resource preparation exited ${code}: ${stderr || stdout}`))
      }
    })
  })
}

test('serializes concurrent writers and leaves one complete published tree', async () => {
  const root = makeFixture()
  try {
    const source = join(root, 'src', 'cortana')
    for (let index = 0; index < 64; index += 1) {
      writeFileSync(join(source, `connector-${index}.py`), 'print("ok")\n'.repeat(4096))
    }

    const [first, second] = await Promise.all([
      prepareInChildProcess(root),
      prepareInChildProcess(root),
    ])
    expect(first).toContain('Prepared desktop connector resources')
    expect(second).toContain('Prepared desktop connector resources')

    const destination = join(root, 'apps', 'desktop-electrobun', 'build', 'cortana-connectors')
    expect(readFileSync(join(destination, 'src', 'cortana', 'connector-63.py'), 'utf8')).toContain(
      'print("ok")'
    )
    const resources = join(root, 'apps', 'desktop-electrobun', 'build')
    expect(existsSync(`${destination}.lock`)).toBe(false)
    expect(readdirSync(resources).filter((entry) => entry.includes('.staging-'))).toEqual([])
    expect(readdirSync(resources).filter((entry) => entry.includes('.previous-'))).toEqual([])
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

function bootstrapFixture(root) {
  const bytes = Buffer.from('synthetic pinned Python archive; never execute')
  const name = 'cpython-3.11.18+20261110-aarch64-apple-darwin-install_only.tar.gz'
  const archive = join(root, 'bootstrap-input.tar.gz')
  writeFileSync(archive, bytes)
  writeFileSync(
    join(root, 'packaging/runtimes/python/distributions-v1.json'),
    JSON.stringify({
      contract_version: 'cortana.python-runtime-distributions.v1',
      python: {
        version: '3.11.18+20261110',
        publisher: 'astral-sh/python-build-standalone',
        release_url: 'https://github.com/astral-sh/python-build-standalone/releases/tag/20261110',
        distributions: {
          'macos-aarch64': {
            name,
            url: `https://github.com/astral-sh/python-build-standalone/releases/download/20261110/${name.replace('+', '%2B')}`,
            size_bytes: bytes.length,
            sha256: createHash('sha256').update(bytes).digest('hex'),
          },
        },
      },
    })
  )
  return { archive, name, bytes }
}

test('stages the pinned interpreter archive with connector and model profiles', () => {
  const root = makeFixture()
  try {
    const fixture = bootstrapFixture(root)
    const destination = prepareResources(root, {
      bootstrapArchive: fixture.archive,
      bootstrapPlatform: 'darwin',
      bootstrapArch: 'arm64',
    })
    expect(readFileSync(join(destination, 'runtime-bootstrap', fixture.name))).toEqual(
      fixture.bytes
    )
    expect(
      JSON.parse(readFileSync(join(destination, 'runtime-bootstrap/manifest.json'), 'utf8'))
        .platform
    ).toBe('macos-aarch64')
    expect(readFileSync(join(destination, 'src/cortana/connector.py'), 'utf8')).toContain('ok')
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('a corrupt interpreter archive preserves the previous complete resource bundle', () => {
  const root = makeFixture()
  try {
    const fixture = bootstrapFixture(root)
    const options = {
      bootstrapArchive: fixture.archive,
      bootstrapPlatform: 'darwin',
      bootstrapArch: 'arm64',
    }
    const destination = prepareResources(root, options)
    writeFileSync(fixture.archive, Buffer.alloc(fixture.bytes.length, 65))
    expect(() => prepareResources(root, options)).toThrow('checksum')
    expect(readFileSync(join(destination, 'runtime-bootstrap', fixture.name))).toEqual(
      fixture.bytes
    )
    expect(readdirSync(join(root, 'apps/desktop-electrobun/build'))).toEqual(['cortana-connectors'])
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})
