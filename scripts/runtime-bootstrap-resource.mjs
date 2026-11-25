import { createHash } from 'node:crypto'
import {
  constants,
  chmodSync,
  closeSync,
  fchmodSync,
  fstatSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  readSync,
  renameSync,
  rmSync,
  unlinkSync,
  writeFileSync,
  writeSync,
} from 'node:fs'
import { join } from 'node:path'

const MAX_ARCHIVE_BYTES = 512 * 1024 * 1024
const TARGETS = {
  'darwin/arm64': ['macos-aarch64', 'aarch64-apple-darwin'],
  'darwin/x64': ['macos-x86_64', 'x86_64-apple-darwin'],
  'linux/arm64': ['linux-aarch64', 'aarch64-unknown-linux-gnu'],
  'linux/x64': ['linux-x86_64', 'x86_64-unknown-linux-gnu'],
  'win32/x64': ['windows-x86_64', 'x86_64-pc-windows-msvc'],
}

export function selectPythonBootstrap(manifest, platform = process.platform, arch = process.arch) {
  const target = TARGETS[`${platform}/${arch}`]
  if (!target) throw new Error('Python bootstrap is unavailable for this Desktop target')
  const distribution = manifest?.python
  const match = /^3\.11\.\d+\+(\d{8})$/.exec(distribution?.version ?? '')
  if (
    manifest?.contract_version !== 'cortana.python-runtime-distributions.v1' ||
    distribution?.publisher !== 'astral-sh/python-build-standalone' ||
    !match ||
    distribution.release_url !==
      `https://github.com/astral-sh/python-build-standalone/releases/tag/${match[1]}`
  ) {
    throw new Error('Invalid Python bootstrap publisher or release')
  }
  const pin = distribution.distributions?.[target[0]]
  const name = `cpython-${distribution.version}-${target[1]}-install_only.tar.gz`
  const url = `https://github.com/astral-sh/python-build-standalone/releases/download/${match[1]}/${name.replace('+', '%2B')}`
  if (
    pin?.name !== name ||
    pin.url !== url ||
    !Number.isSafeInteger(pin.size_bytes) ||
    pin.size_bytes <= 0 ||
    pin.size_bytes > MAX_ARCHIVE_BYTES ||
    !/^[a-f0-9]{64}$/.test(pin.sha256)
  ) {
    throw new Error('Invalid Python bootstrap archive pin')
  }
  return Object.freeze({
    platform: target[0],
    version: distribution.version,
    archive: Object.freeze({ name, url, size_bytes: pin.size_bytes, sha256: pin.sha256 }),
  })
}

function copyPinnedArchive(source, destination, pin) {
  const metadata = lstatSync(source)
  if (!metadata.isFile() || metadata.isSymbolicLink() || metadata.size !== pin.size_bytes) {
    throw new Error('Python bootstrap archive is not a matching regular file')
  }
  const input = openSync(
    source,
    constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0)
  )
  let output
  try {
    const opened = fstatSync(input)
    if (!opened.isFile() || opened.size !== pin.size_bytes)
      throw new Error('Python bootstrap archive changed before verification')
    if (destination) output = openSync(destination, 'wx', 0o600)
    const hash = createHash('sha256')
    const buffer = Buffer.alloc(64 * 1024)
    let total = 0
    for (;;) {
      const length = readSync(input, buffer, 0, buffer.length, null)
      if (length === 0) break
      total += length
      if (total > pin.size_bytes) throw new Error('Python bootstrap archive exceeds its pin')
      hash.update(buffer.subarray(0, length))
      if (output !== undefined) {
        let written = 0
        while (written < length) {
          const count = writeSync(output, buffer, written, length - written)
          if (count === 0) throw new Error('Python bootstrap archive write did not progress')
          written += count
        }
      }
    }
    if (total !== pin.size_bytes || hash.digest('hex') !== pin.sha256)
      throw new Error('Python bootstrap archive checksum mismatch')
    if (output !== undefined) fchmodSync(output, 0o644)
  } catch (error) {
    if (output !== undefined) {
      closeSync(output)
      output = undefined
      unlinkSync(destination)
    }
    throw error
  } finally {
    closeSync(input)
    if (output !== undefined) closeSync(output)
  }
}

function readSelection(root, platform, arch) {
  const path = join(root, 'packaging/runtimes/python/distributions-v1.json')
  const metadata = lstatSync(path)
  if (!metadata.isFile() || metadata.isSymbolicLink() || metadata.size > 1024 * 1024)
    throw new Error('Invalid Python bootstrap manifest file')
  return selectPythonBootstrap(JSON.parse(readFileSync(path, 'utf8')), platform, arch)
}

export async function ensurePythonBootstrapArchive(
  root,
  { platform = process.platform, arch = process.arch, fetchArchive = fetch } = {}
) {
  const { archive: pin } = readSelection(root, platform, arch)
  const cache = join(root, 'apps/desktop-electrobun/build/runtime-bootstrap-cache')
  mkdirSync(cache, { recursive: true, mode: 0o700 })
  if (!lstatSync(cache).isDirectory() || lstatSync(cache).isSymbolicLink())
    throw new Error('Invalid Python bootstrap cache directory')
  const destination = join(cache, `${pin.sha256}.tar.gz`)
  if (existsSync(destination)) {
    copyPinnedArchive(destination, undefined, pin)
    return destination
  }
  const temporary = mkdtempSync(join(cache, '.download-'))
  const archive = join(temporary, 'archive')
  const signal = AbortSignal.timeout(120_000)
  let reader
  let output
  try {
    let url = pin.url
    let response
    for (let redirects = 0; redirects <= 5; redirects++) {
      response = await fetchArchive(url, { redirect: 'manual', signal, credentials: 'omit' })
      if (![301, 302, 303, 307, 308].includes(response.status)) break
      await response.body?.cancel()
      const location = response.headers.get('location')
      if (!location || redirects === 5) throw new Error('Invalid Python bootstrap redirect')
      const next = new URL(location, url)
      if (
        next.protocol !== 'https:' ||
        next.username ||
        next.password ||
        next.port ||
        ![
          'github.com',
          'release-assets.githubusercontent.com',
          'objects.githubusercontent.com',
        ].includes(next.hostname)
      )
        throw new Error('Invalid Python bootstrap redirect host')
      url = next.href
    }
    if (response.status !== 200 || !response.body) {
      await response.body?.cancel()
      throw new Error('Python bootstrap download failed')
    }
    reader = response.body.getReader()
    output = openSync(archive, 'wx', 0o600)
    const hash = createHash('sha256')
    let total = 0
    for (;;) {
      const { value, done } = await reader.read()
      if (done) break
      total += value.byteLength
      if (total > pin.size_bytes) throw new Error('Python bootstrap download exceeds its pin')
      hash.update(value)
      let offset = 0
      while (offset < value.byteLength) {
        const count = writeSync(output, value, offset, value.byteLength - offset)
        if (!count) throw new Error('Python bootstrap download write did not progress')
        offset += count
      }
    }
    if (total !== pin.size_bytes || hash.digest('hex') !== pin.sha256)
      throw new Error('Python bootstrap download checksum mismatch')
    closeSync(output)
    output = undefined
    renameSync(archive, destination)
    return destination
  } finally {
    if (reader) await reader.cancel().catch(() => {})
    if (output !== undefined) closeSync(output)
    rmSync(temporary, { recursive: true, force: true })
  }
}

export function copyPythonBootstrapResource(
  root,
  staging,
  archive,
  platform = process.platform,
  arch = process.arch
) {
  const selection = readSelection(root, platform, arch)
  const destination = join(staging, 'runtime-bootstrap')
  mkdirSync(destination, { mode: 0o755 })
  chmodSync(destination, 0o755)
  copyPinnedArchive(archive, join(destination, selection.archive.name), selection.archive)
  writeFileSync(
    join(destination, 'manifest.json'),
    `${JSON.stringify({ contract_version: 'cortana.runtime-bootstrap-resource.v1', ...selection }, null, 2)}\n`,
    { flag: 'wx', mode: 0o644 }
  )
  chmodSync(join(destination, 'manifest.json'), 0o644)
  return {
    archive: join('runtime-bootstrap', selection.archive.name),
    platform: selection.platform,
  }
}
