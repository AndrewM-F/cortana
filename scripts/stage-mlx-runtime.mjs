import { spawnSync } from 'node:child_process'
import {
  chmodSync,
  closeSync,
  constants,
  existsSync,
  fstatSync,
  fchmodSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readSync,
  readFileSync,
  readdirSync,
  renameSync,
  rmSync,
  writeSync,
} from 'node:fs'
import { dirname, isAbsolute, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const REQUIRED_BUNDLES = [
  'mlx-swift_Cmlx.bundle',
  'swift-transformers_Hub.bundle',
  'swift-crypto_Crypto.bundle',
]
const MAX_BYTES = 1024 * 1024 * 1024
const MAX_ENTRIES = 4096

export function buildAndStageMlxRuntime({
  root,
  sidecarDirectory,
  platform = process.platform,
  architecture = process.arch,
  execute = executeSwift,
}) {
  if (platform !== 'darwin' || architecture !== 'arm64') return null
  const packageDirectory = join(root, 'packaging', 'runtimes', 'mlx-embeddings')
  const lockPath = join(packageDirectory, 'Package.resolved')
  const lock = readFileSync(lockPath)
  const args = [
    'build',
    '--configuration',
    'release',
    '--disable-automatic-resolution',
    '--jobs',
    '2',
  ]
  execute(args, packageDirectory, false)
  const binaryDirectory = execute([...args, '--show-bin-path'], packageDirectory, true).trim()
  if (!readFileSync(lockPath).equals(lock)) throw new Error('MLX build changed its dependency lock')
  if (!isAbsolute(binaryDirectory)) throw new Error('Swift returned an invalid MLX build directory')
  return stageBuiltMlxRuntime({ binaryDirectory, sidecarDirectory })
}

function executeSwift(args, cwd, capture) {
  const result = spawnSync('swift', args, {
    cwd,
    encoding: 'utf8',
    stdio: capture ? ['ignore', 'pipe', 'inherit'] : 'inherit',
    maxBuffer: 1024 * 1024,
  })
  if (result.error || result.status !== 0) throw new Error('Swift MLX release build failed')
  return result.stdout ?? ''
}

export function stageBuiltMlxRuntime({ binaryDirectory, sidecarDirectory }) {
  const files = []
  let totalBytes = 0
  let entries = 0
  function inspect(path, depth = 0) {
    const metadata = lstatSync(path)
    if (++entries > MAX_ENTRIES || depth > 16 || metadata.isSymbolicLink()) {
      throw new Error('MLX runtime resources must be bounded regular files and directories')
    }
    if (metadata.isDirectory()) {
      for (const name of readdirSync(path)) inspect(join(path, name), depth + 1)
    } else if (metadata.isFile()) {
      totalBytes += metadata.size
      if (totalBytes > MAX_BYTES) throw new Error('MLX runtime resource size exceeds its limit')
      files.push({ path, bytes: metadata.size, executable: depth === 0 })
    } else {
      throw new Error('MLX runtime resources must be regular files and directories')
    }
  }

  if (!lstatSync(binaryDirectory).isDirectory()) throw new Error('Invalid MLX build directory')
  const executable = join(binaryDirectory, 'mlx-embeddings')
  if (!lstatSync(executable).isFile()) throw new Error('MLX executable must be a regular file')
  inspect(executable)
  const resourceBundles = readdirSync(binaryDirectory).filter((name) => name.endsWith('.bundle'))
  if (
    resourceBundles.length !== REQUIRED_BUNDLES.length ||
    REQUIRED_BUNDLES.some((name) => !resourceBundles.includes(name))
  ) {
    throw new Error('MLX runtime resource bundle set does not match the pinned package')
  }
  for (const bundle of REQUIRED_BUNDLES) {
    const path = join(binaryDirectory, bundle)
    if (!lstatSync(path).isDirectory()) throw new Error('Invalid MLX runtime resource bundle')
    inspect(path)
  }
  const metalLibrary = join(
    binaryDirectory,
    'mlx-swift_Cmlx.bundle',
    'Contents',
    'Resources',
    'default.metallib'
  )
  if (!files.some((file) => file.path === metalLibrary && file.bytes > 0)) {
    throw new Error('MLX runtime is missing its compiled Metal library')
  }

  mkdirSync(sidecarDirectory, { recursive: true })
  const sidecars = lstatSync(sidecarDirectory)
  if (!sidecars.isDirectory() || sidecars.isSymbolicLink())
    throw new Error('Invalid sidecar directory')
  const destination = join(sidecarDirectory, 'mlx')
  if (existsSync(destination) && !lstatSync(destination).isDirectory()) {
    throw new Error('Invalid staged MLX runtime directory')
  }
  let staging = mkdtempSync(join(sidecarDirectory, '.mlx-staging-'))
  let previous = null
  try {
    for (const file of files) {
      const target = join(staging, relative(binaryDirectory, file.path))
      mkdirSync(dirname(target), { recursive: true })
      copyRegularFile(file, target)
    }
    normalizeDirectoryPermissions(staging)
    if (existsSync(destination)) {
      previous = `${staging}.previous`
      renameSync(destination, previous)
    }
    try {
      renameSync(staging, destination)
      staging = null
    } catch (error) {
      if (previous) renameSync(previous, destination)
      previous = null
      throw error
    }
    return {
      executable: join(destination, 'mlx-embeddings'),
      resourceBundles: REQUIRED_BUNDLES.slice(),
    }
  } finally {
    if (staging) rmSync(staging, { recursive: true, force: true })
    if (previous) rmSync(previous, { recursive: true, force: true })
  }
}

function copyRegularFile(file, target) {
  const source = openSync(
    file.path,
    constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0)
  )
  let output
  try {
    const metadata = fstatSync(source)
    if (!metadata.isFile() || metadata.size !== file.bytes)
      throw new Error('MLX build file changed')
    output = openSync(target, 'wx', file.executable ? 0o755 : 0o644)
    const buffer = Buffer.alloc(64 * 1024)
    let copied = 0
    while (true) {
      const count = readSync(source, buffer, 0, buffer.length, null)
      if (!count) break
      copied += count
      if (copied > file.bytes) throw new Error('MLX build file changed')
      let written = 0
      while (written < count) {
        const countWritten = writeSync(output, buffer, written, count - written)
        if (countWritten === 0) throw new Error('Unable to write MLX runtime file')
        written += countWritten
      }
    }
    if (copied !== file.bytes) throw new Error('MLX build file changed')
    fchmodSync(output, file.executable ? 0o755 : 0o644)
  } finally {
    closeSync(source)
    if (output !== undefined) closeSync(output)
  }
}

function normalizeDirectoryPermissions(path) {
  for (const entry of readdirSync(path, { withFileTypes: true })) {
    if (entry.isDirectory()) normalizeDirectoryPermissions(join(path, entry.name))
  }
  chmodSync(path, 0o755)
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [action, root, sidecars, ...extra] = process.argv.slice(2)
  if (action !== 'build' || !root || !sidecars || extra.length) {
    console.error('usage: stage-mlx-runtime.mjs build <repository-root> <sidecar-directory>')
    process.exitCode = 1
  } else {
    try {
      const staged = buildAndStageMlxRuntime({
        root: resolve(root),
        sidecarDirectory: resolve(sidecars),
      })
      if (staged) console.log(`Staged MLX runtime: ${staged.executable}`)
    } catch (error) {
      console.error(`Unable to stage MLX runtime: ${error.message}`)
      process.exitCode = 1
    }
  }
}
