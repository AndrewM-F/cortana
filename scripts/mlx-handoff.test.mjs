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
import { importMlxWorkspace, sealMlxWorkspace, shouldImportMlxRelease } from './mlx-handoff.mjs'

const host = { platform: 'darwin', arch: 'arm64' }
const env = {
  CIRCLECI: 'true',
  CIRCLE_PROJECT_ID: '4f849386-d530-4570-8f19-a7514df64210',
  CIRCLE_PIPELINE_ID: '11111111-1111-1111-1111-111111111111',
  CIRCLE_WORKFLOW_ID: '22222222-2222-2222-2222-222222222222',
  CIRCLE_TAG: 'v1.2.3',
  CIRCLE_SHA1: 'a'.repeat(40),
}
const workspaceEnv = { ...env, CORTANA_MLX_STAGE_WORKSPACE: '/tmp/cortana-mlx-input/cortana-mlx' }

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
  cpSync(new URL('../' + lockPath, import.meta.url), join(root, lockPath))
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
    env,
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
  importMlxWorkspace(f)
  assert.equal(readFileSync(join(f.sidecars, 'mlx', f.metal), 'utf8'), 'stub compiled shaders')
  assert.equal(readFileSync(join(f.sidecars, 'cortana'), 'utf8'), 'other sidecar')
  assert.equal(existsSync(join(f.sidecars, 'mlx', 'mlx-stage-receipt.json')), false)
})

test('rejects wrong source, tag, pipeline, workflow, target, or pin', (t) => {
  const f = fixture(t)
  for (const [name, value] of [
    ['CIRCLE_SHA1', 'b'.repeat(40)],
    ['CIRCLE_TAG', 'v1.2.4'],
    ['CIRCLE_PIPELINE_ID', '33333333-3333-3333-3333-333333333333'],
    ['CIRCLE_WORKFLOW_ID', '44444444-4444-4444-4444-444444444444'],
    ['CIRCLE_PROJECT_ID', '55555555-5555-5555-5555-555555555555'],
  ])
    assert.throws(
      () => importMlxWorkspace({ ...f, env: { ...env, [name]: value } }),
      /handoff|mismatch/
    )
  assert.throws(() => importMlxWorkspace({ ...f, host: { ...host, arch: 'x64' } }), /native/)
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
