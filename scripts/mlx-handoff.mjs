// Internal workflow only; never executable artifacts, signing keys, or publication.
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import {
  closeSync,
  constants,
  fstatSync,
  lstatSync,
  mkdtempSync,
  openSync,
  readSync,
  readdirSync,
  renameSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { stageBuiltMlxRuntime } from './stage-mlx-runtime.mjs'

const receiptName = 'mlx-stage-receipt.json'
const schema = 'cortana.circleci-mlx-workspace.v1'
const project = '4f849386-d530-4570-8f19-a7514df64210'
const lock = 'd9d6d784ae451cc1308707870cfb92cd7a7b59d92ad08c038b41da122e5a823c'
const lockPath = 'packaging/runtimes/mlx-embeddings/Package.resolved'
const uuid = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/
const maxBytes = 1024 * 1024 * 1024
const maxManifest = 2 * 1024 * 1024
const maxEntries = 4100
const safeFilename = /^[a-zA-Z0-9][a-zA-Z0-9+ ._-]{0,180}$/

// IDs are binders in the same workflow, not credentials or portable attestations.
function identity(env, host) {
  if (
    host.platform !== 'darwin' ||
    host.arch !== 'arm64' ||
    env.CIRCLECI !== 'true' ||
    env.CIRCLE_PROJECT_ID !== project ||
    !uuid.test(env.CIRCLE_PIPELINE_ID ?? '') ||
    !uuid.test(env.CIRCLE_WORKFLOW_ID ?? '') ||
    !/^[a-f0-9]{40}$/.test(env.CIRCLE_SHA1 ?? '') ||
    !/^v(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)$/.test(env.CIRCLE_TAG ?? '')
  )
    throw Error('MLX handoff requires the tagged native Cortana CircleCI workflow')
  return {
    project,
    pipeline: env.CIRCLE_PIPELINE_ID,
    workflow: env.CIRCLE_WORKFLOW_ID,
    sha: env.CIRCLE_SHA1,
    tag: env.CIRCLE_TAG,
    target: 'macos-arm64',
    xcode: '26.6',
    lock,
  }
}

function visitFile(path, maxSize, consume) {
  const handle = openSync(path, constants.O_RDONLY | constants.O_NONBLOCK | constants.O_NOFOLLOW)
  try {
    const stat = fstatSync(handle)
    if (!stat.isFile() || stat.nlink !== 1 || stat.size > maxSize || stat.mode & 0o7000)
      throw Error('Invalid MLX workspace file')
    const result = consume(handle, stat)
    const after = fstatSync(handle)
    if (
      after.size !== stat.size ||
      after.mtimeMs !== stat.mtimeMs ||
      after.ctimeMs !== stat.ctimeMs
    )
      throw Error('MLX workspace file changed')
    return result
  } finally {
    closeSync(handle)
  }
}

function shaFile(path, maxSize) {
  return visitFile(path, maxSize, (handle, stat) => {
    const digest = createHash('sha256')
    const buf = Buffer.allocUnsafe(64 * 1024)
    let remaining = stat.size
    for (let n; (n = readSync(handle, buf, 0, buf.length, null));) {
      remaining -= n
      if (remaining < 0) throw Error('MLX workspace file grew')
      digest.update(buf.subarray(0, n))
    }
    if (remaining !== 0) throw Error('MLX workspace file truncated')
    return { bytes: stat.size, mode: stat.mode & 0o777, sha256: digest.digest('hex') }
  })
}

function inventory(root) {
  const list = []
  let bytes = 0
  let entries = 0
  function walk(dir, prefix = '', depth = 0) {
    const st = lstatSync(dir)
    if (!st.isDirectory() || st.isSymbolicLink() || st.mode & 0o7000 || depth > 16)
      throw Error('Invalid MLX workspace directory')
    for (const leaf of readdirSync(dir).toSorted()) {
      if (++entries > maxEntries || !safeFilename.test(leaf))
        throw Error('Invalid MLX workspace inventory')
      const key = prefix ? `${prefix}/${leaf}` : leaf
      const path = join(dir, leaf)
      const entry = lstatSync(path)
      if (entry.isDirectory()) {
        list.push({ path: key, directory: true })
        walk(path, key, depth + 1)
      } else {
        if (!entry.isFile() || entry.isSymbolicLink())
          throw Error('Unexpected non-regular MLX workspace entry')
        const item = shaFile(path, maxBytes - bytes)
        if (item.mode !== (key === 'mlx-embeddings' ? 0o755 : 0o644))
          throw Error('Unexpected MLX workspace executable or file mode')
        bytes += item.bytes
        list.push({ path: key, ...item })
      }
    }
  }
  walk(root)
  return list
}

function requireLock(root) {
  if (shaFile(join(root, lockPath), 32 * 1024).sha256 !== lock)
    throw Error('MLX handoff requires the exact reviewed Swift lock')
}

function receipt(root) {
  return visitFile(join(root, receiptName), maxManifest, (fd, st) => {
    const data = Buffer.alloc(st.size)
    let got = 0
    while (got < data.length) {
      const n = readSync(fd, data, got, data.length - got, null)
      if (!n) throw Error('Truncated MLX receipt')
      got += n
    }
    return JSON.parse(data.toString('utf8'))
  })
}

function validateTopLevel(root) {
  const st = lstatSync(root)
  if (
    !st.isDirectory() ||
    st.isSymbolicLink() ||
    readdirSync(root).toSorted().join(',') !== [receiptName, 'mlx'].toSorted().join(',')
  )
    throw Error('Unexpected MLX handoff workspace layout')
}

export function shouldImportMlxRelease({ release, env = process.env, host = process }) {
  const taggedArmMac =
    release &&
    env.CIRCLECI === 'true' &&
    typeof env.CIRCLE_TAG === 'string' &&
    env.CIRCLE_TAG.length > 0 &&
    host.platform === 'darwin' &&
    host.arch === 'arm64'
  if (env.CORTANA_MLX_STAGE_WORKSPACE !== undefined && !taggedArmMac)
    throw Error('MLX handoff workspace is supported only in the tagged hosted Apple Silicon build')
  if (taggedArmMac && env.CORTANA_MLX_STAGE_WORKSPACE !== '/tmp/cortana-mlx-input/cortana-mlx')
    throw Error('Hosted Apple Silicon release requires the verified MLX workspace; no rebuild')
  return taggedArmMac
}

export function sealMlxWorkspace({ root, workspace, env = process.env, host = process }) {
  const scope = identity(env, host)
  requireLock(root)
  if (readdirSync(workspace).join(',') !== 'mlx')
    throw Error('Expected fresh MLX handoff workspace')
  const proof = { schema, scope, inventory: inventory(join(workspace, 'mlx')) }
  writeFileSync(join(workspace, receiptName), JSON.stringify(proof) + '\n', {
    flag: 'wx',
    mode: 0o600,
  })
}

export function importMlxWorkspace({
  root,
  workspace,
  sidecars,
  env = process.env,
  host = process,
}) {
  const scope = identity(env, host)
  requireLock(root)
  validateTopLevel(workspace)
  const incoming = join(workspace, 'mlx')
  const recorded = receipt(workspace)
  // No receipt-provided path ever opens a file. Compare with a fresh physical inventory.
  const expected = { schema, scope, inventory: inventory(incoming) }
  assert.deepEqual(recorded, expected, 'MLX workspace receipt or digest mismatch')
  const scratch = mkdtempSync(join(sidecars, '.mlx-verified-'))
  try {
    stageBuiltMlxRuntime({ binaryDirectory: incoming, sidecarDirectory: scratch })
    const staged = join(scratch, 'mlx')
    assert.deepEqual(inventory(staged), expected.inventory, 'Staged MLX tree differs from receipt')
    renameSync(staged, join(sidecars, 'mlx'))
  } finally {
    rmSync(scratch, { recursive: true, force: true })
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [verb, root, workspace, ...rest] = process.argv.slice(2)
  if (verb !== 'seal' || !root || !workspace || rest.length)
    throw Error('Usage: mlx-handoff.mjs seal ROOT WORKSPACE')
  sealMlxWorkspace({ root, workspace })
}
