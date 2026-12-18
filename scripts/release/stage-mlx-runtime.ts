import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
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
  writeFileSync,
  writeSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { hostedDesktopIdentity } from './hosted-desktop-build.ts'

const REQUIRED_BUNDLES = [
  'mlx-swift_Cmlx.bundle',
  'swift-transformers_Hub.bundle',
  'swift-crypto_Crypto.bundle',
]
const MAX_BYTES = 1024 * 1024 * 1024
const MAX_ENTRIES = 4096

// Review a replacement lock and macro source together. The digest binds the entire
// resolved graph, including its swift-syntax compiler-plugin dependency.
// Xcode 26.6 and 27.2 are reviewed and pinned. Adding a version requires review.
const REVIEWED_MACRO_LOCK_SHA256 =
  'd9d6d784ae451cc1308707870cfb92cd7a7b59d92ad08c038b41da122e5a823c'
const REVIEWED_MACRO = {
  packageIdentity: 'mlx-swift-lm',
  targetName: 'MLXHuggingFaceMacros',
  fingerprint: '6352907543270ae9c61fcaf59cb3e07b0b989ea1',
}

type PrivacyFile = { path: string; data: Buffer }
type RuntimeFile = { path: string; bytes: number; executable: boolean }

function macroBuildPlan(lock: Buffer, derivedData: string, env: NodeJS.ProcessEnv) {
  if (env.CORTANA_MLX_PINNED_MACRO_APPROVAL === undefined) return undefined
  const gitlab =
    env.GITLAB_CI === 'true' &&
    /^[1-9][0-9]{0,19}$/.test(env.CI_PIPELINE_ID ?? '') &&
    /^[1-9][0-9]{0,19}$/.test(env.CI_JOB_ID ?? '')
  const github =
    env.GITHUB_ACTIONS === 'true' && hostedDesktopIdentity(env).platform === 'macos-arm64'
  if (env.CORTANA_MLX_PINNED_MACRO_APPROVAL !== '1' || (!gitlab && !github))
    throw new Error('Pinned MLX macro approval requires an opted-in CI build')
  if (createHash('sha256').update(lock).digest('hex') !== REVIEWED_MACRO_LOCK_SHA256)
    throw new Error('Pinned MLX macro approval requires the exact reviewed Swift lock')
  const pin = JSON.parse(lock.toString('utf8')).pins.filter(
    (item: { identity: string }) => item.identity === REVIEWED_MACRO.packageIdentity
  )
  if (
    pin.length !== 1 ||
    pin[0].kind !== 'remoteSourceControl' ||
    pin[0].location !== 'https://github.com/ml-explore/mlx-swift-lm' ||
    pin[0].state.revision !== REVIEWED_MACRO.fingerprint
  )
    throw new Error('Reviewed MLX macro dependency identity does not match the Swift lock')

  const home = join(derivedData, 'xcode-home')
  const temporary = join(home, 'tmp')
  const security = join(home, 'Library', 'org.swift.swiftpm', 'security')
  const child: NodeJS.ProcessEnv = { HOME: home, CFFIXED_USER_HOME: home, TMPDIR: temporary }
  for (const key of ['PATH', 'DEVELOPER_DIR', 'LANG', 'LC_ALL']) {
    if (env[key]) child[key] = env[key]
  }
  return { child, security, temporary, record: JSON.stringify([REVIEWED_MACRO]) + '\n' }
}

function macroBuildEnvironment(lock: Buffer, derivedData: string, env: NodeJS.ProcessEnv) {
  const plan = macroBuildPlan(lock, derivedData, env)
  if (!plan) return undefined
  mkdirSync(plan.security, { recursive: true, mode: 0o700 })
  mkdirSync(plan.temporary, { mode: 0o700 })
  // The trust record is private to this build.
  writeFileSync(join(plan.security, 'macros.json'), plan.record, { flag: 'wx', mode: 0o600 })
  return plan.child
}

class MlxBundleSetMismatch extends Error {}

const safeBundleName = (name: string) =>
  /^[A-Za-z0-9_+-][A-Za-z0-9_.+-]{0,89}[.]bundle$/.test(name) ? name : '<invalid name>'

function checkedXcodeVersion(text: string) {
  const version = /^Xcode (26[.]6|27[.]2)(?:[.]0)?\r?\nBuild version [A-Za-z0-9]+\s*$/u.exec(text)
  if (!version) throw new Error('Pinned MLX macro approval requires reviewed Xcode 26.6 or 27.2')
  return version[1]
}

function bundleMismatchError(error: MlxBundleSetMismatch, swiftText: string) {
  const version =
    /^Apple Swift version (\d+(?:[.]\d+){1,3})\b/m.exec(swiftText)?.[1] ?? 'unavailable'
  return new Error(`${error.message}; Apple Swift version: ${version}`, { cause: error })
}

export function buildAndStageMlxRuntime({
  root,
  sidecarDirectory,
  platform = process.platform,
  architecture = process.arch,
  execute = executeXcode,
  swiftVersion = readSwiftVersion,
  xcodeVersion = readXcodeVersion,
  env = process.env,
}: {
  root: string
  sidecarDirectory: string
  platform?: string
  architecture?: string
  execute?: (args: readonly string[], cwd: string, env: NodeJS.ProcessEnv | undefined) => void
  swiftVersion?: () => string
  xcodeVersion?: () => string
  env?: NodeJS.ProcessEnv
}) {
  if (platform !== 'darwin' || architecture !== 'arm64') return null
  const packageDirectory = join(root, 'packaging', 'runtimes', 'mlx-embeddings')
  const lockPath = join(packageDirectory, 'Package.resolved')
  const lock = readFileSync(lockPath)
  const derivedData = mkdtempSync(join(tmpdir(), 'cortana-mlx-xcode-'))
  try {
    const childEnv = macroBuildEnvironment(lock, derivedData, env)
    if (childEnv) {
      const version = checkedXcodeVersion(xcodeVersion())
      console.log(`MLX Xcode version: ${version}; lock: ${REVIEWED_MACRO_LOCK_SHA256}`)
    }
    // mlx-swift's Cmlx target obtains default.metallib from Xcode's Metal
    // compiler. A successful plain "swift build" need not emit that bundle.
    execute(mlxBuildArguments(derivedData), packageDirectory, childEnv)
    if (!readFileSync(lockPath).equals(lock))
      throw new Error('MLX build changed its dependency lock')
    // Fresh DerivedData and an exact Release layout: never discover a previous
    // executable by searching other build or checkout directories.
    return stageBuiltMlxRuntime({
      binaryDirectory: join(derivedData, 'Build', 'Products', 'Release'),
      sidecarDirectory,
    })
  } catch (error) {
    if (error instanceof MlxBundleSetMismatch) {
      let swiftText = ''
      try {
        swiftText = swiftVersion()
      } catch {
        // Preserve the original exact-set failure if the diagnostic is unavailable.
      }
      throw bundleMismatchError(error, swiftText)
    }
    throw error
  } finally {
    rmSync(derivedData, { recursive: true, force: true })
  }
}

function mlxBuildArguments(derivedData: string) {
  return [
    '-scheme',
    'mlx-embeddings',
    '-configuration',
    'Release',
    '-destination',
    'platform=macOS,arch=arm64',
    '-derivedDataPath',
    derivedData,
    '-disableAutomaticPackageResolution',
    '-onlyUsePackageVersionsFromResolvedFile',
    '-jobs',
    '2',
    'build',
  ]
}

function executeXcode(args: readonly string[], cwd: string, env: NodeJS.ProcessEnv | undefined) {
  const result = spawnSync('/usr/bin/xcodebuild', args, { cwd, env, stdio: 'inherit' })
  if (result.error || result.status !== 0) throw new Error('MLX Xcode release build failed')
}

function readSwiftVersion() {
  const result = spawnSync('xcrun', ['swift', '--version'], {
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'ignore'],
    maxBuffer: 4096,
    timeout: 5000,
  })
  return result.status === 0 ? result.stdout : ''
}

function readXcodeVersion() {
  const result = spawnSync('/usr/bin/xcodebuild', ['-version'], {
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'ignore'],
    maxBuffer: 4096,
    timeout: 5000,
  })
  return result.status === 0 ? result.stdout : ''
}

export function stageBuiltMlxRuntime({
  binaryDirectory,
  sidecarDirectory,
  decodePrivacyInfo = decodeBundleInfo,
}: {
  binaryDirectory: string
  sidecarDirectory: string
  decodePrivacyInfo?: (data: Buffer) => unknown
}) {
  const files: RuntimeFile[] = []
  let totalBytes = 0
  let entries = 0
  function inspect(path: string, depth = 0) {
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
  const resourceBundles = readdirSync(binaryDirectory)
    .filter((name) => name.endsWith('.bundle'))
    .toSorted()
  const missing = REQUIRED_BUNDLES.filter((name) => !resourceBundles.includes(name))
  const unexpected: string[] = []
  const privacy: PrivacyFile[] = []
  for (const bundle of resourceBundles) {
    const path = join(binaryDirectory, bundle)
    if (REQUIRED_BUNDLES.includes(bundle)) {
      if (!lstatSync(path).isDirectory()) throw new Error('Invalid MLX runtime resource bundle')
      inspect(path)
    } else if (OPTIONAL_PRIVACY_BUNDLES.has(bundle)) {
      try {
        privacy.push(...inspectPrivacyBundle(path, decodePrivacyInfo))
      } catch {
        unexpected.push(bundle)
      }
    } else {
      unexpected.push(bundle)
    }
  }
  if (missing.length || unexpected.length) {
    const detail = [
      missing.length ? `missing ${missing.join(', ')}` : '',
      unexpected.length
        ? `unexpected ${unexpected.slice(0, 24).map(safeBundleName).join(', ')}`
        : '',
    ]
      .filter(Boolean)
      .join('; ')
    throw new MlxBundleSetMismatch(
      `MLX runtime resource bundle set does not match the pinned package (${detail})`
    )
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
  let staging: string | null = mkdtempSync(join(sidecarDirectory, '.mlx-staging-'))
  let previous: string | null = null
  try {
    for (const file of files) {
      const target = join(staging, relative(binaryDirectory, file.path))
      mkdirSync(dirname(target), { recursive: true })
      copyRegularFile(file, target)
    }
    for (const file of privacy) {
      const target = join(staging, relative(binaryDirectory, file.path))
      mkdirSync(dirname(target), { recursive: true })
      writeFileSync(target, file.data, { flag: 'wx', mode: 0o644 })
      chmodSync(target, 0o644)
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
      resourceBundles,
    }
  } finally {
    if (staging) rmSync(staging, { recursive: true, force: true })
    if (previous) rmSync(previous, { recursive: true, force: true })
  }
}

// Swift Crypto 4.5.2, Package.resolved revision da9d28d69ebe3894b18376c8f2395c2f37b8448f.
// The exact upstream files under Sources/<target>/PrivacyInfo.xcprivacy are identical.
// These are optional outputs, not a claim any particular toolchain emits all three.
const OPTIONAL_PRIVACY_BUNDLES = new Set([
  'swift-crypto_CCryptoBoringSSL.bundle',
  'swift-crypto_CCryptoBoringSSLShims.bundle',
  'swift-crypto_CXKCPShims.bundle',
])
const PRIVACY_SIZE = 398
const PRIVACY_SHA256 = '42fb8a30dd8d7ba0900e1bf17fe64ed8c12cfdb8a9c791ab6b4e1eceb0f299c0'
const MANIFEST = 'PrivacyInfo.xcprivacy'
const INFO_MAX = 16 * 1024

function exactLayout(dir: string, required: string[], optional: string[] = []) {
  const st = lstatSync(dir)
  if (!st.isDirectory() || st.isSymbolicLink()) throw new Error('Invalid privacy bundle directory')
  const names = readdirSync(dir)
  if (
    required.some((name) => !names.includes(name)) ||
    names.some((name) => !required.includes(name) && !optional.includes(name))
  )
    throw new Error('Invalid privacy bundle layout')
  return names
}

// Read once via descriptor and stage these exact inspected bytes, never a second file walk.
function snapshotPrivacyFile(path: string, max: number) {
  const fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK)
  try {
    const st = fstatSync(fd)
    if (!st.isFile() || st.nlink !== 1 || st.mode & 0o111 || st.size < 1 || st.size > max)
      throw new Error('Invalid privacy bundle file')
    const data = Buffer.alloc(st.size)
    let size = 0
    while (size < data.length) {
      const count = readSync(fd, data, size, data.length - size, null)
      if (!count) throw new Error('Privacy file changed')
      size += count
    }
    const after = fstatSync(fd)
    if (after.size !== st.size || after.mtimeMs !== st.mtimeMs || after.ctimeMs !== st.ctimeMs)
      throw new Error('Privacy file changed')
    return { path, data }
  } finally {
    closeSync(fd)
  }
}

function inspectPrivacyBundle(path: string, decode: (data: Buffer) => unknown): PrivacyFile[] {
  if (lstatSync(path).isSymbolicLink() || !lstatSync(path).isDirectory())
    throw new Error('Invalid privacy bundle path')
  const root = readdirSync(path)
  let manifest: PrivacyFile
  let info: PrivacyFile | undefined
  if (root.includes('Contents')) {
    exactLayout(path, ['Contents'])
    const contents = join(path, 'Contents')
    const children = exactLayout(contents, ['Resources'], ['Info.plist'])
    const resources = join(contents, 'Resources')
    exactLayout(resources, [MANIFEST])
    manifest = snapshotPrivacyFile(join(resources, MANIFEST), PRIVACY_SIZE)
    if (children.includes('Info.plist'))
      info = snapshotPrivacyFile(join(contents, 'Info.plist'), INFO_MAX)
  } else {
    exactLayout(path, [MANIFEST], ['Info.plist'])
    manifest = snapshotPrivacyFile(join(path, MANIFEST), PRIVACY_SIZE)
    if (root.includes('Info.plist')) info = snapshotPrivacyFile(join(path, 'Info.plist'), INFO_MAX)
  }
  if (
    manifest.data.length !== PRIVACY_SIZE ||
    createHash('sha256').update(manifest.data).digest('hex') !== PRIVACY_SHA256
  )
    throw new Error('Swift Crypto privacy manifest differs from pinned source')
  if (!info) return [manifest]
  return [manifest, { path: info.path, data: canonicalBundleInfo(decode(info.data)) }]
}

const BUNDLE_INFO_STRINGS = new Set([
  'BuildMachineOSBuild',
  'CFBundleDevelopmentRegion',
  'CFBundleIdentifier',
  'CFBundleInfoDictionaryVersion',
  'CFBundleName',
  'CFBundleShortVersionString',
  'CFBundleVersion',
  'DTCompiler',
  'DTPlatformBuild',
  'DTPlatformName',
  'DTPlatformVersion',
  'DTSDKBuild',
  'DTSDKName',
  'DTXcode',
  'DTXcodeBuild',
  'LSMinimumSystemVersion',
])
function canonicalBundleInfo(input: unknown) {
  const info = input as Record<string, unknown> | null
  if (
    !info ||
    typeof info !== 'object' ||
    Array.isArray(info) ||
    info.CFBundlePackageType !== 'BNDL' ||
    typeof info.CFBundleIdentifier !== 'string'
  )
    throw new Error('Expected generated resource-only Info.plist')
  for (const [key, value] of Object.entries(info)) {
    if (key === 'CFBundlePackageType') continue
    if (key === 'CFBundleSupportedPlatforms') {
      if (!Array.isArray(value) || value.length !== 1 || value[0] !== 'MacOSX')
        throw new Error('Unexpected resource bundle platforms')
      continue
    }
    if (
      !BUNDLE_INFO_STRINGS.has(key) ||
      typeof value !== 'string' ||
      !/^[A-Za-z0-9][-A-Za-z0-9._ +]{0,199}$/.test(value)
    )
      throw new Error('Unexpected generated resource bundle metadata')
  }
  // The reviewed keys and values contain no XML special characters. Never
  // retain unchecked trailers, opaque objects, or executable plist metadata.
  const fields = Object.entries(info)
    .toSorted(([a], [b]) => a.localeCompare(b))
    .map(
      ([key, value]) =>
        `  <key>${key}</key>\n  ${
          Array.isArray(value)
            ? '<array><string>MacOSX</string></array>'
            : `<string>${value}</string>`
        }`
    )
  return Buffer.from(
    '<?xml version="1.0" encoding="UTF-8"?>\n' +
      '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n' +
      '<plist version="1.0">\n<dict>\n' +
      fields.join('\n') +
      '\n</dict>\n</plist>\n'
  )
}

function decodeBundleInfo(data: Buffer): unknown {
  const decoded = spawnSync('/usr/bin/plutil', ['-convert', 'json', '-o', '-', '-'], {
    input: data,
    encoding: 'utf8',
    stdio: ['pipe', 'pipe', 'ignore'],
    timeout: 5000,
    maxBuffer: 32 * 1024,
  })
  if (decoded.error || decoded.status !== 0) throw new Error('Invalid generated Info.plist')
  return JSON.parse(decoded.stdout)
}

function copyRegularFile(file: RuntimeFile, target: string) {
  const source = openSync(
    file.path,
    constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0)
  )
  let output: number | undefined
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

function normalizeDirectoryPermissions(path: string) {
  for (const entry of readdirSync(path, { withFileTypes: true })) {
    if (entry.isDirectory()) normalizeDirectoryPermissions(join(path, entry.name))
  }
  chmodSync(path, 0o755)
}

export const mlxStagingContract = Object.freeze({
  requiredBundles: REQUIRED_BUNDLES,
  optionalPrivacyBundles: OPTIONAL_PRIVACY_BUNDLES,
  maxBytes: MAX_BYTES,
  maxEntries: MAX_ENTRIES,
  safeBundleName,
  canonicalBundleInfo,
  privacySize: PRIVACY_SIZE,
  privacySha256: PRIVACY_SHA256,
  manifest: MANIFEST,
  infoMax: INFO_MAX,
  bundleSetMismatch: (message: string) => new MlxBundleSetMismatch(message),
})

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [action, root, sidecars, ...extra] = process.argv.slice(2)
  if (action !== 'build' || !root || !sidecars || extra.length) {
    console.error('usage: stage-mlx-runtime.ts build <repository-root> <sidecar-directory>')
    process.exitCode = 1
  } else {
    try {
      const { runMlxBuild } = await import('../../tools/host/mlx-build.ts')
      const { stageBuiltMlxRuntimeEffect } = await import('../../tools/host/mlx-stage.ts')
      const { runHostCli } = await import('../../tools/host/operation-effect.ts')
      const staged = await runHostCli((signal) =>
        runMlxBuild({
          root: resolve(root),
          sidecarDirectory: resolve(sidecars),
          signal,
          prepareEnvironmentPlan: macroBuildPlan,
          buildArguments: mlxBuildArguments,
          stage: stageBuiltMlxRuntime,
          stageEffect: (options) =>
            stageBuiltMlxRuntimeEffect({ ...options, contract: mlxStagingContract }),
          isBundleMismatch: (error) => error instanceof MlxBundleSetMismatch,
          checkedXcodeVersion,
          bundleMismatchError,
          reviewedLock: REVIEWED_MACRO_LOCK_SHA256,
        })
      )
      if (staged) console.log(`Staged MLX runtime: ${staged.executable}`)
    } catch (error) {
      console.error(`Unable to stage MLX runtime: ${(error as Error).message}`)
      process.exitCode = 1
    }
  }
}
