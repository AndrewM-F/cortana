import assert from 'node:assert/strict'
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  statSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'

import { buildAndStageMlxRuntime, stageBuiltMlxRuntime } from './stage-mlx-runtime.mjs'

const bundles = [
  'mlx-swift_Cmlx.bundle',
  'swift-transformers_Hub.bundle',
  'swift-crypto_Crypto.bundle',
]

function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'cortana-mlx-staging-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const built = join(root, 'release')
  const sidecars = join(root, 'sidecars')
  mkdirSync(built)
  mkdirSync(sidecars)
  writeFileSync(join(built, 'mlx-embeddings'), 'synthetic executable')
  chmodSync(join(built, 'mlx-embeddings'), 0o755)
  for (const bundle of bundles) {
    mkdirSync(join(built, bundle, 'Contents', 'Resources'), { recursive: true })
    writeFileSync(join(built, bundle, 'Contents', 'Resources', 'fixture'), bundle)
  }
  writeFileSync(
    join(built, bundles[0], 'Contents', 'Resources', 'default.metallib'),
    'synthetic Metal library'
  )
  return { root, built, sidecars }
}

test('stages the executable with every required bundle beside it', (t) => {
  const { built, sidecars } = fixture(t)
  const result = stageBuiltMlxRuntime({ binaryDirectory: built, sidecarDirectory: sidecars })
  assert.equal(result.executable, join(sidecars, 'mlx', 'mlx-embeddings'))
  assert.equal(readFileSync(result.executable, 'utf8'), 'synthetic executable')
  for (const bundle of bundles) {
    assert.equal(
      readFileSync(join(sidecars, 'mlx', bundle, 'Contents', 'Resources', 'fixture'), 'utf8'),
      bundle
    )
  }
})

test('a missing Metal resource bundle preserves an existing staged runtime', (t) => {
  const { built, sidecars } = fixture(t)
  const first = stageBuiltMlxRuntime({ binaryDirectory: built, sidecarDirectory: sidecars })
  rmSync(join(built, bundles[0]), { recursive: true })
  assert.throws(
    () => stageBuiltMlxRuntime({ binaryDirectory: built, sidecarDirectory: sidecars }),
    /resource/
  )
  assert.equal(readFileSync(first.executable, 'utf8'), 'synthetic executable')
})

test('rejects a bundle that omits its compiled Metal library', (t) => {
  const { built, sidecars } = fixture(t)
  rmSync(join(built, bundles[0], 'Contents', 'Resources', 'default.metallib'))
  assert.throws(
    () => stageBuiltMlxRuntime({ binaryDirectory: built, sidecarDirectory: sidecars }),
    /Metal/
  )
  assert.equal(existsSync(join(sidecars, 'mlx')), false)
})

test('rejects symlinked executables and resource entries before publication', (t) => {
  const { root, built, sidecars } = fixture(t)
  const outside = join(root, 'outside')
  writeFileSync(outside, 'outside synthetic data')
  symlinkSync(outside, join(built, bundles[0], 'Contents', 'Resources', 'linked'))
  assert.throws(
    () => stageBuiltMlxRuntime({ binaryDirectory: built, sidecarDirectory: sidecars }),
    /regular/
  )
  assert.equal(existsSync(join(sidecars, 'mlx')), false)
  rmSync(join(built, bundles[0], 'Contents', 'Resources', 'linked'))
  rmSync(join(built, 'mlx-embeddings'))
  symlinkSync(outside, join(built, 'mlx-embeddings'))
  assert.throws(
    () => stageBuiltMlxRuntime({ binaryDirectory: built, sidecarDirectory: sidecars }),
    /regular/
  )
})

test('replaces only the owned MLX directory and leaves other sidecars intact', (t) => {
  const { built, sidecars } = fixture(t)
  writeFileSync(join(sidecars, 'cortana'), 'other runtime')
  const first = stageBuiltMlxRuntime({ binaryDirectory: built, sidecarDirectory: sidecars })
  writeFileSync(join(built, 'mlx-embeddings'), 'replacement synthetic executable')
  stageBuiltMlxRuntime({ binaryDirectory: built, sidecarDirectory: sidecars })
  assert.equal(readFileSync(first.executable, 'utf8'), 'replacement synthetic executable')
  assert.equal(readFileSync(join(sidecars, 'cortana'), 'utf8'), 'other runtime')
})

test(
  'POSIX runtime permissions do not inherit a private build umask',
  { skip: process.platform === 'win32' },
  (t) => {
    const previous = process.umask(0o077)
    try {
      const { built, sidecars } = fixture(t)
      const result = stageBuiltMlxRuntime({ binaryDirectory: built, sidecarDirectory: sidecars })
      assert.equal(statSync(join(sidecars, 'mlx')).mode & 0o777, 0o755)
      assert.equal(statSync(result.executable).mode & 0o777, 0o755)
      assert.equal(
        statSync(join(sidecars, 'mlx', bundles[0], 'Contents', 'Resources')).mode & 0o777,
        0o755
      )
      assert.equal(
        statSync(join(sidecars, 'mlx', bundles[0], 'Contents', 'Resources', 'default.metallib'))
          .mode & 0o777,
        0o644
      )
    } finally {
      process.umask(previous)
    }
  }
)

test('non-Apple-Silicon builds do not invoke Swift or stage MLX', (t) => {
  const { root, sidecars } = fixture(t)
  for (const [platform, architecture] of [
    ['linux', 'x64'],
    ['win32', 'x64'],
    ['darwin', 'x64'],
  ]) {
    assert.equal(
      buildAndStageMlxRuntime({
        root,
        sidecarDirectory: sidecars,
        platform,
        architecture,
        execute: () => assert.fail('unsupported host must not invoke Swift'),
      }),
      null
    )
  }
  assert.equal(existsSync(join(sidecars, 'mlx')), false)
})

test('builds with the pinned Swift package before staging the reported release directory', (t) => {
  const { root, built, sidecars } = fixture(t)
  const packageDirectory = join(root, 'packaging', 'runtimes', 'mlx-embeddings')
  mkdirSync(packageDirectory, { recursive: true })
  writeFileSync(join(packageDirectory, 'Package.resolved'), 'synthetic pinned dependency lock')
  const commands = []
  const result = buildAndStageMlxRuntime({
    root,
    sidecarDirectory: sidecars,
    platform: 'darwin',
    architecture: 'arm64',
    execute: (args, cwd, capture) => {
      commands.push({ args, cwd, capture })
      return capture ? `${built}\n` : ''
    },
  })
  assert.equal(commands.length, 2)
  for (const command of commands) {
    assert.equal(command.cwd, packageDirectory)
    assert.ok(command.args.includes('--disable-automatic-resolution'))
    assert.ok(command.args.includes('release'))
    assert.deepEqual(
      command.args.slice(command.args.indexOf('--jobs'), command.args.indexOf('--jobs') + 2),
      ['--jobs', '2']
    )
  }
  assert.ok(commands[1].args.includes('--show-bin-path'))
  assert.equal(readFileSync(result.executable, 'utf8'), 'synthetic executable')
})

test('refuses staging if the build changes its dependency lock', (t) => {
  const { root, built, sidecars } = fixture(t)
  const packageDirectory = join(root, 'packaging', 'runtimes', 'mlx-embeddings')
  mkdirSync(packageDirectory, { recursive: true })
  const lock = join(packageDirectory, 'Package.resolved')
  writeFileSync(lock, 'synthetic original lock')
  assert.throws(
    () =>
      buildAndStageMlxRuntime({
        root,
        sidecarDirectory: sidecars,
        platform: 'darwin',
        architecture: 'arm64',
        execute: (_args, _cwd, capture) => {
          writeFileSync(lock, 'synthetic changed lock')
          return capture ? built : ''
        },
      }),
    /lock/
  )
  assert.equal(existsSync(join(sidecars, 'mlx')), false)
})
