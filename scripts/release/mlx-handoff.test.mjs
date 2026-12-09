import assert from 'node:assert/strict'
import {
  chmodSync,
  cpSync,
  existsSync,
  linkSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import test from 'node:test'
import {
  importMlxWorkspace,
  sealMlxWorkspace,
  shouldImportMlxRelease,
  verifyMlxWorkspace,
} from './mlx-handoff.mjs'

const host = { platform: 'darwin', arch: 'arm64' }
const env = {
  GITLAB_CI: 'true',
  CI_SERVER_URL: 'https://gitlab.com',
  CI_PROJECT_PATH: 'adea-ai/ade/cortana',
  CI_COMMIT_REF_PROTECTED: 'true',
  CI_PIPELINE_ID: '3139139525',
  CI_PIPELINE_IID: '1234',
  CI_JOB_ID: '18539153590',
  CI_COMMIT_TAG: 'v1.2.3',
  CI_COMMIT_SHA: 'a'.repeat(40),
}
const workspaceEnv = {
  ...env,
  CI_JOB_ID: '18539153591',
  CORTANA_MLX_PREPARE_JOB_ID: env.CI_JOB_ID,
  CORTANA_MLX_STAGE_WORKSPACE: '/tmp/cortana-mlx-input/cortana-mlx',
}

function write(dir, file, data, mode = 0o644) {
  const dest = join(dir, file)
  mkdirSync(dirname(dest), { recursive: true })
  writeFileSync(dest, data)
  chmodSync(dest, mode)
}

function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'mlx-handoff-test-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const lockPath = 'packaging/runtimes/mlx-embeddings/Package.resolved'
  mkdirSync(dirname(join(root, lockPath)), { recursive: true })
  cpSync(new URL('../../' + lockPath, import.meta.url), join(root, lockPath))
  const workspace = join(root, 'workspace')
  const sidecars = join(root, 'sidecars')
  const mlx = join(workspace, 'mlx')
  write(mlx, 'mlx-embeddings', 'test native helper bytes', 0o755)
  const metal = 'mlx-swift_Cmlx.bundle/Contents/Resources/default.metallib'
  write(mlx, metal, 'stub compiled shaders')
  write(mlx, 'swift-crypto_Crypto.bundle/fixture', 'crypto fixture')
  write(mlx, 'swift-transformers_Hub.bundle/fixture', 'hub fixture')
  write(sidecars, 'cortana', 'other sidecar')
  sealMlxWorkspace({ root, workspace, env, host })
  return {
    root,
    workspace,
    sidecars,
    env: workspaceEnv,
    host,
    metal,
    mlx,
    receipt: join(workspace, 'mlx-stage-receipt.json'),
  }
}

test('hosted arm64 tag requires fixed workspace and never falls back, legacy paths unchanged', () => {
  assert.equal(shouldImportMlxRelease({ release: true, env: workspaceEnv, host }), true)
  assert.throws(() => shouldImportMlxRelease({ release: true, env, host }), /no rebuild/)
  assert.throws(
    () =>
      shouldImportMlxRelease({
        release: true,
        env: { ...env, CORTANA_MLX_STAGE_WORKSPACE: '/tmp/other' },
        host,
      }),
    /no rebuild/
  )
  assert.throws(
    () => shouldImportMlxRelease({ release: false, env: workspaceEnv, host }),
    /only in the tagged/
  )
  assert.throws(
    () =>
      shouldImportMlxRelease({
        release: true,
        env: workspaceEnv,
        host: { platform: 'darwin', arch: 'x64' },
      }),
    /only in the tagged/
  )
  assert.equal(shouldImportMlxRelease({ release: false, env, host }), false)
  assert.equal(shouldImportMlxRelease({ release: true, env: {}, host }), false)
})

test('imports exact workspace after normal sidecar cleanup without copying receipt into app', (t) => {
  const f = fixture(t)
  assert.equal(verifyMlxWorkspace(f).scope.job, env.CI_JOB_ID)
  importMlxWorkspace(f)
  assert.equal(readFileSync(join(f.sidecars, 'mlx', f.metal), 'utf8'), 'stub compiled shaders')
  assert.equal(readFileSync(join(f.sidecars, 'cortana'), 'utf8'), 'other sidecar')
  assert.equal(existsSync(join(f.sidecars, 'mlx', 'mlx-stage-receipt.json')), false)
})

test('rejects wrong source, tag, pipeline, workflow, target, or pin', (t) => {
  const f = fixture(t)
  for (const [name, value] of [
    ['CI_COMMIT_SHA', 'b'.repeat(40)],
    ['CI_COMMIT_TAG', 'v1.2.4'],
    ['CI_PIPELINE_ID', '3139139999'],
    ['CI_PIPELINE_IID', '9999'],
    ['CI_JOB_ID', env.CI_JOB_ID],
    ['CORTANA_MLX_PREPARE_JOB_ID', undefined],
    ['CORTANA_MLX_PREPARE_JOB_ID', '18539999999'],
    ['CI_PROJECT_PATH', 'adea-ai/ade/adea'],
    ['CI_SERVER_URL', 'https://gitlab.example.com'],
    ['CI_COMMIT_REF_PROTECTED', 'false'],
  ])
    assert.throws(
      () => importMlxWorkspace({ ...f, env: { ...workspaceEnv, [name]: value } }),
      /handoff|mismatch/
    )
  assert.throws(() => importMlxWorkspace({ ...f, host: { ...host, arch: 'x64' } }), /Apple silicon/)
  writeFileSync(join(f.root, 'packaging/runtimes/mlx-embeddings/Package.resolved'), '{}')
  assert.throws(() => importMlxWorkspace(f), /exact reviewed Swift lock/)
  assert.equal(existsSync(join(f.sidecars, 'mlx')), false)
})

test('rejects extra, missing, link, traversal manifest, mode, and changed helper or Metal bytes', (t) => {
  for (const mode of [
    'extra-workspace',
    'extra-asset',
    'missing',
    'symlink',
    'hardlink',
    'receipt-dir',
    'traversal',
    'mode',
    'helper-bytes',
    'metal-bytes',
  ]) {
    const f = fixture(t)
    const helper = join(f.mlx, 'mlx-embeddings')
    const metal = join(f.mlx, f.metal)
    switch (mode) {
      case 'extra-workspace':
        writeFileSync(join(f.workspace, 'logs'), 'unexpected')
        break
      case 'extra-asset':
        writeFileSync(join(f.mlx, 'extra'), 'unexpected')
        break
      case 'missing':
        rmSync(metal)
        break
      case 'symlink':
        rmSync(metal)
        symlinkSync(helper, metal)
        break
      case 'hardlink':
        rmSync(metal)
        linkSync(helper, metal)
        break
      case 'receipt-dir':
        rmSync(f.receipt)
        mkdirSync(f.receipt)
        break
      case 'traversal': {
        const record = JSON.parse(readFileSync(f.receipt, 'utf8'))
        record.inventory[0].path = '../../not-opened'
        writeFileSync(f.receipt, JSON.stringify(record))
        break
      }
      case 'mode':
        chmodSync(helper, 0o4755)
        break
      case 'helper-bytes':
        writeFileSync(helper, 'other native helper bytes')
        break
      case 'metal-bytes':
        writeFileSync(metal, 'edited shader bytes')
        break
    }
    assert.throws(() => importMlxWorkspace(f), undefined, mode)
    assert.equal(existsSync(join(f.sidecars, 'mlx')), false, mode)
  }
})
