import { createHash } from 'node:crypto'
import { createReadStream } from 'node:fs'
import { lstat, mkdir, mkdtemp, open, rename, rm } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import registry from '../../../packaging/runtimes/registry-v1.json'

type ArchivePin = { name: string; url: string; size_bytes: number; sha256: string }

const hostTargets: Record<string, string> = {
  'darwin/arm64': 'macos-aarch64',
  'darwin/x64': 'macos-x86_64',
  'linux/arm64': 'linux-aarch64',
  'linux/x64': 'linux-x86_64',
  'win32/x64': 'windows-x86_64',
}
const redirectHosts = new Set([
  'github.com',
  'release-assets.githubusercontent.com',
  'objects.githubusercontent.com',
])

export function nativeArchivePin(platform: string, architecture: string): ArchivePin {
  const target = hostTargets[`${platform}/${architecture}`]
  const cpu = registry.packages.find((entry) => entry.id === `llama.cpp-${target}-cpu`)
  const pin = cpu?.archives.at(0)
  if (
    !target ||
    !cpu?.installable ||
    cpu.publisher !== 'ggml-org/llama.cpp' ||
    !/^b[0-9]+$/.test(cpu.version) ||
    cpu.archives.length !== 1 ||
    !pin ||
    !/^llama-[a-z0-9._-]+\.(?:tar\.gz|zip)$/.test(pin.name) ||
    pin.url !==
      `https://github.com/ggml-org/llama.cpp/releases/download/${cpu.version}/${pin.name}` ||
    !Number.isSafeInteger(pin.size_bytes) ||
    pin.size_bytes < 1 ||
    pin.size_bytes > 512 * 1024 * 1024 ||
    !/^[a-f\d]{64}$/.test(pin.sha256)
  ) {
    throw new Error('No valid pinned native CPU runtime for this desktop target')
  }
  if (platform === 'darwin' && architecture === 'arm64') {
    const metal = registry.packages.find((entry) => entry.id === `llama.cpp-${target}-metal`)
    if (!metal?.installable || JSON.stringify(metal.archives) !== JSON.stringify(cpu.archives))
      throw new Error('Apple Silicon CPU and Metal runtime archive pins differ')
  }
  return pin
}

async function verified(path: string, pin: ArchivePin) {
  const metadata = await lstat(path).catch((error) => {
    if (error.code === 'ENOENT') return undefined
    throw error
  })
  if (!metadata?.isFile() || metadata.size !== pin.size_bytes) return false
  const hash = createHash('sha256')
  let total = 0
  for await (const chunk of createReadStream(path)) {
    total += chunk.length
    if (total > pin.size_bytes) return false
    hash.update(chunk)
  }
  return total === pin.size_bytes && hash.digest('hex') === pin.sha256
}

async function download(pin: ArchivePin, path: string) {
  let url = new URL(pin.url)
  const signal = AbortSignal.timeout(120_000)
  for (let redirects = 0; redirects <= 5; redirects++) {
    const response = await fetch(url, { redirect: 'manual', credentials: 'omit', signal })
    if ([301, 302, 303, 307, 308].includes(response.status)) {
      await response.body?.cancel()
      const location = response.headers.get('location')
      if (redirects === 5 || !location) throw new Error('Invalid native runtime archive redirect')
      url = new URL(location, url)
      if (
        url.protocol !== 'https:' ||
        url.username ||
        url.password ||
        url.port ||
        !redirectHosts.has(url.hostname)
      ) {
        throw new Error('Unexpected native runtime archive redirect host')
      }
      continue
    }
    if (response.status !== 200 || !response.body) {
      await response.body?.cancel()
      throw new Error(`Native runtime download failed (HTTP ${response.status})`)
    }
    const file = await open(path, 'wx', 0o644)
    try {
      let total = 0
      for await (const chunk of response.body) {
        total += chunk.length
        if (total > pin.size_bytes) throw new Error('Native runtime download exceeds its pin')
        await file.writeFile(chunk)
      }
    } finally {
      await file.close()
    }
    return
  }
  throw new Error('Native runtime redirect limit exceeded')
}

export async function stageNativeRuntime(output: string) {
  const pin = nativeArchivePin(process.platform, process.arch)
  await mkdir(output, { recursive: true })
  if (!(await lstat(output)).isDirectory()) throw new Error('Invalid runtime bundle directory')
  const destination = join(output, 'llama-runtime.archive')
  if (await verified(destination, pin)) return destination
  const temporary = await mkdtemp(join(dirname(output), '.native-runtime-'))
  try {
    const archive = join(temporary, pin.name)
    await download(pin, archive)
    if (!(await verified(archive, pin))) throw new Error('Native runtime archive checksum mismatch')
    await rename(archive, destination)
  } finally {
    await rm(temporary, { force: true, recursive: true })
  }
  return destination
}
