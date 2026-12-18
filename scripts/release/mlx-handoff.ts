// Internal workflow only; never executable artifacts, signing keys, or publication.
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import {
  type Stats,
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
import { stageBuiltMlxRuntime, mlxStagingContract } from './stage-mlx-runtime.ts'
import { runHostCli } from '../../tools/host/operation-effect.ts'
import { runMlxHandoff } from '../../tools/host/mlx-handoff.ts'

const receiptName = 'mlx-stage-receipt.json'
const schema = 'cortana.mlx-workspace.v2'
const project = 'adea-ai/ade/cortana'
const server = 'https://gitlab.com'
const lock = 'd9d6d784ae451cc1308707870cfb92cd7a7b59d92ad08c038b41da122e5a823c'
const lockPath = 'packaging/runtimes/mlx-embeddings/Package.resolved'
// GitLab has no workflow UUID: the pipeline id and iid are the binders, and the job id names the
// runner that compiled the runtime. All three are numeric and scoped to this project.
const positive = /^[1-9]\d{0,19}$/
const maxBytes = 1024 * 1024 * 1024
const maxManifest = 2 * 1024 * 1024
const maxEntries = 4100
const safeFilename = /^[a-zA-Z0-9][a-zA-Z0-9+ ._-]{0,180}$/

type HostedIdentityEnv = Readonly<Record<string, string | undefined>>
type Host = Readonly<{ platform: string; arch: string }>
type OptionalIdentity = Readonly<{ env?: HostedIdentityEnv; host?: Host }>
type WorkspaceOptions = Readonly<{ root: string; workspace: string }> & OptionalIdentity

// The identity a sealed runtime is bound to. It is a binder between the job that compiled the MLX
// runtime and the job that assembles the release, in one pipeline: not a credential, and not a
// portable attestation.
//
// GitLab: a protected tag pipeline of this project on gitlab.com, on native Apple silicon. The
// prepare and daily share the pipeline ids, not the job id. The parent artifact is selected by
// the named GitLab needs edge; its dotenv report identifies the actual producing job.
function identity(env: HostedIdentityEnv, host: Host) {
  if (
    host.platform !== 'darwin' ||
    host.arch !== 'arm64' ||
    env.GITLAB_CI !== 'true' ||
    env.CI_SERVER_URL !== server ||
    env.CI_PROJECT_PATH !== project ||
    env.CI_COMMIT_REF_PROTECTED !== 'true' ||
    !positive.test(env.CI_PIPELINE_ID ?? '') ||
    !positive.test(env.CI_PIPELINE_IID ?? '') ||
    !positive.test(env.CI_JOB_ID ?? '') ||
    !/^[a-f0-9]{40}$/.test(env.CI_COMMIT_SHA ?? '') ||
    !/^v(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)$/.test(env.CI_COMMIT_TAG ?? '')
  )
    throw Error('MLX handoff requires a protected tag pipeline of this project on Apple silicon')
  return {
    project,
    pipeline: env.CI_PIPELINE_ID,
    pipelineIid: env.CI_PIPELINE_IID,
    job: env.CI_JOB_ID,
    sha: env.CI_COMMIT_SHA,
    tag: env.CI_COMMIT_TAG,
    target: 'macos-arm64',
    xcode: '26.6',
    lock,
  }
}

export const mlxHandoffContract = Object.freeze({
  receiptName,
  schema,
  lock,
  lockPath,
  positive,
  maxBytes,
  maxManifest,
  maxEntries,
  safeFilename,
  identity,
  stagingContract: mlxStagingContract,
})

function visitFile<T>(path: string, maxSize: number, consume: (handle: number, stat: Stats) => T) {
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

function shaFile(path: string, maxSize: number) {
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

function inventory(root: string) {
  const list: (
    | { path: string; directory: true }
    | { path: string; bytes: number; mode: number; sha256: string }
  )[] = []
  let bytes = 0
  let entries = 0
  function walk(dir: string, prefix = '', depth = 0) {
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

function requireLock(root: string) {
  if (shaFile(join(root, lockPath), 32 * 1024).sha256 !== lock)
    throw Error('MLX handoff requires the exact reviewed Swift lock')
}

function receipt(root: string) {
  return visitFile(join(root, receiptName), maxManifest, (fd: number, st: { size: number }) => {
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

function validateTopLevel(root: string) {
  const st = lstatSync(root)
  if (
    !st.isDirectory() ||
    st.isSymbolicLink() ||
    readdirSync(root).toSorted().join(',') !== [receiptName, 'mlx'].toSorted().join(',')
  )
    throw Error('Unexpected MLX handoff workspace layout')
}

export function shouldImportMlxRelease({
  release,
  env = process.env,
  host = process,
}: Readonly<{ release: boolean }> & OptionalIdentity) {
  const taggedArmMac =
    release &&
    env.GITLAB_CI === 'true' &&
    typeof env.CI_COMMIT_TAG === 'string' &&
    env.CI_COMMIT_TAG.length > 0 &&
    host.platform === 'darwin' &&
    host.arch === 'arm64'
  if (env.CORTANA_MLX_STAGE_WORKSPACE !== undefined && !taggedArmMac)
    throw Error('MLX handoff workspace is supported only in the tagged Apple Silicon build')
  if (taggedArmMac && env.CORTANA_MLX_STAGE_WORKSPACE !== '/tmp/cortana-mlx-input/cortana-mlx')
    throw Error('Apple Silicon release requires the verified MLX workspace; no rebuild')
  return taggedArmMac
}

export function sealMlxWorkspace({
  root,
  workspace,
  env = process.env,
  host = process,
}: WorkspaceOptions) {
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

export function verifyMlxWorkspace({
  root,
  workspace,
  env = process.env,
  host = process,
}: WorkspaceOptions) {
  const consumer = identity(env, host)
  const producerJob = env.CORTANA_MLX_PREPARE_JOB_ID
  if (!positive.test(producerJob ?? '') || producerJob === consumer.job)
    throw Error('MLX handoff requires the separate preparation job from the same pipeline')
  const scope = { ...consumer, job: producerJob }
  requireLock(root)
  validateTopLevel(workspace)
  const incoming = join(workspace, 'mlx')
  const recorded = receipt(workspace)
  // No receipt-provided path ever opens a file. Compare with a fresh physical inventory.
  const expected = { schema, scope, inventory: inventory(incoming) }
  assert.deepEqual(recorded, expected, 'MLX workspace receipt or digest mismatch')
  return expected
}

export function importMlxWorkspace({
  root,
  workspace,
  sidecars,
  env = process.env,
  host = process,
}: WorkspaceOptions & Readonly<{ sidecars: string }>) {
  const expected = verifyMlxWorkspace({ root, workspace, env, host })
  const incoming = join(workspace, 'mlx')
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
  if ((verb !== 'seal' && verb !== 'verify') || !root || !workspace || rest.length)
    throw Error('Usage: mlx-handoff.ts <seal|verify> ROOT WORKSPACE')
  await runHostCli((signal) => runMlxHandoff({ verb, root, workspace, signal }))
}
