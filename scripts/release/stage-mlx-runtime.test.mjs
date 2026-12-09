import assert from 'node:assert/strict'
import {
  chmodSync,
  cpSync,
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

// Base64 retains the exact upstream bytes (including its final blank line).
const privacy = Buffer.from(
  readFileSync(
    new URL('../fixtures/swift-crypto-4.5.2-privacy.xcprivacy.b64', import.meta.url),
    'ascii'
  ),
  'base64'
)
const sslBundle = 'swift-crypto_CCryptoBoringSSL.bundle'

function makePrivacyBundle(built, name = sslBundle, structured = true) {
  const root = join(built, name)
  const resources = structured ? join(root, 'Contents', 'Resources') : root
  mkdirSync(resources, { recursive: true })
  const path = join(resources, 'PrivacyInfo.xcprivacy')
  writeFileSync(path, privacy)
  return { root, resources, path }
}

test('stages only an exact pinned optional dependency in either explicitly allowed package layout form', (t) => {
  for (const structured of [false, true]) {
    const { built, sidecars } = fixture(t)
    const bundle = makePrivacyBundle(built, sslBundle, structured)
    const result = stageBuiltMlxRuntime({ binaryDirectory: built, sidecarDirectory: sidecars })
    assert.deepEqual(result.resourceBundles, [...bundles, sslBundle].toSorted())
    assert.deepEqual(
      readFileSync(
        join(
          sidecars,
          'mlx',
          sslBundle,
          ...(structured ? ['Contents', 'Resources'] : []),
          'PrivacyInfo.xcprivacy'
        )
      ),
      privacy
    )
    assert.equal(statSync(bundle.path).mode & 0o111, 0)
  }
})

test('rejects a valid manifest under unknown name, wrong bytes or unexpected topology', (t) => {
  for (const risk of [
    'unknown',
    'wrong-content',
    'extra-file',
    'extra-directory',
    'symlink',
    'execute-bit',
  ]) {
    const { built, sidecars } = fixture(t)
    const bundle = makePrivacyBundle(
      built,
      risk === 'unknown' ? 'unknown_dependency.bundle' : sslBundle
    )
    if (risk === 'wrong-content') writeFileSync(bundle.path, Buffer.alloc(398, 32))
    if (risk === 'extra-file') writeFileSync(join(bundle.resources, 'model.json'), 'fixture')
    if (risk === 'extra-directory') mkdirSync(join(bundle.root, 'Contents', 'MacOS'))
    if (risk === 'symlink') {
      rmSync(bundle.path)
      symlinkSync(join(built, 'mlx-embeddings'), bundle.path)
    }
    if (risk === 'execute-bit') chmodSync(bundle.path, 0o755)
    assert.throws(
      () => stageBuiltMlxRuntime({ binaryDirectory: built, sidecarDirectory: sidecars }),
      /unexpected/
    )
    assert.equal(existsSync(join(sidecars, 'mlx')), false)
  }
})

test('accepts an Info.plist only when decoded schema is resource-only and serializes trusted fields', (t) => {
  const { built, sidecars } = fixture(t)
  const { root } = makePrivacyBundle(built)
  const Info = Buffer.from('synthetic decoded bytes; do not preserve')
  writeFileSync(join(root, 'Contents', 'Info.plist'), Info)
  const opts = { binaryDirectory: built, sidecarDirectory: sidecars }
  const generated = {
    CFBundlePackageType: 'BNDL',
    CFBundleIdentifier: 'org.swift.swiftpm.swift-crypto.CCryptoBoringSSL',
    CFBundleSupportedPlatforms: ['MacOSX'],
  }
  assert.throws(
    () =>
      stageBuiltMlxRuntime({
        ...opts,
        decodePrivacyInfo: () => ({ ...generated, CFBundleExecutable: 'fixture' }),
      }),
    /unexpected/
  )
  assert.throws(
    () =>
      stageBuiltMlxRuntime({
        ...opts,
        decodePrivacyInfo: () => {
          throw Error('invalid plist')
        },
      }),
    /unexpected/
  )
  const result = stageBuiltMlxRuntime({
    ...opts,
    decodePrivacyInfo: (data) => {
      assert.deepEqual(data, Info)
      return generated
    },
  })
  assert.ok(result.resourceBundles.includes(sslBundle))
  const staged = readFileSync(join(sidecars, 'mlx', sslBundle, 'Contents', 'Info.plist'), 'utf8')
  assert.match(staged, /<key>CFBundlePackageType<\/key>/)
  assert.doesNotMatch(staged, /synthetic decoded bytes/)
})

test('names the missing required bundle', (t) => {
  const { built, sidecars } = fixture(t)
  rmSync(join(built, bundles[2]), { recursive: true })
  assert.throws(
    () => stageBuiltMlxRuntime({ binaryDirectory: built, sidecarDirectory: sidecars }),
    /missing swift-crypto_Crypto\.bundle/
  )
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

test('builds the exact locked Xcode product into fresh DerivedData before staging', (t) => {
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
    execute: (args, cwd) => {
      const derived = args[args.indexOf('-derivedDataPath') + 1]
      commands.push({ args, cwd, derived })
      const products = join(derived, 'Build', 'Products', 'Release')
      mkdirSync(products, { recursive: true })
      cpSync(built, products, { recursive: true })
    },
  })
  assert.equal(commands.length, 1)
  const [command] = commands
  assert.equal(command.cwd, packageDirectory)
  assert.deepEqual(command.args, [
    '-scheme',
    'mlx-embeddings',
    '-configuration',
    'Release',
    '-destination',
    'platform=macOS,arch=arm64',
    '-derivedDataPath',
    command.derived,
    '-disableAutomaticPackageResolution',
    '-onlyUsePackageVersionsFromResolvedFile',
    '-jobs',
    '2',
    'build',
  ])
  assert.equal(existsSync(command.derived), false)
  assert.deepEqual(result.resourceBundles, bundles.toSorted())
  assert.equal(readFileSync(result.executable, 'utf8'), 'synthetic executable')
})

test('exact-set failures list safe basenames and Swift version but do not stage anything', (t) => {
  const { root, built, sidecars } = fixture(t)
  const packageDirectory = join(root, 'packaging', 'runtimes', 'mlx-embeddings')
  mkdirSync(packageDirectory, { recursive: true })
  writeFileSync(join(packageDirectory, 'Package.resolved'), 'synthetic pinned dependency lock')
  mkdirSync(join(built, 'unknown.bundle'))
  if (process.platform !== 'win32') mkdirSync(join(built, 'escape\nmalicious.bundle'))
  assert.throws(
    () =>
      buildAndStageMlxRuntime({
        root,
        sidecarDirectory: sidecars,
        platform: 'darwin',
        architecture: 'arm64',
        swiftVersion: () => 'Apple Swift version 6.3.2 (private-path)\nTarget: untrusted',
        execute: (args) => {
          const products = join(
            args[args.indexOf('-derivedDataPath') + 1],
            'Build',
            'Products',
            'Release'
          )
          mkdirSync(products, { recursive: true })
          cpSync(built, products, { recursive: true })
        },
      }),
    (error) => {
      assert.match(error.message, /unexpected .*unknown[.]bundle/)
      assert.match(error.message, /Apple Swift version: 6[.]3[.]2$/)
      assert.doesNotMatch(error.message, /private-path|malicious|untrusted/)
      return true
    }
  )
  assert.equal(existsSync(join(sidecars, 'mlx')), false)
})

test('refuses staging if the build changes its dependency lock', (t) => {
  const { root, sidecars } = fixture(t)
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
        execute: () => writeFileSync(lock, 'synthetic changed lock'),
      }),
    /lock/
  )
  assert.equal(existsSync(join(sidecars, 'mlx')), false)
})

function macroFixture(t) {
  const { root, sidecars } = fixture(t)
  const packageDirectory = join(root, 'packaging', 'runtimes', 'mlx-embeddings')
  mkdirSync(packageDirectory, { recursive: true })
  const lockPath = join(packageDirectory, 'Package.resolved')
  writeFileSync(
    lockPath,
    readFileSync(
      new URL('../../packaging/runtimes/mlx-embeddings/Package.resolved', import.meta.url)
    )
  )
  return {
    lockPath,
    options: {
      root,
      sidecarDirectory: sidecars,
      platform: 'darwin',
      architecture: 'arm64',
      xcodeVersion: () => 'Xcode 26.6\nBuild version 17F100\n',
      env: {
        CORTANA_MLX_PINNED_MACRO_APPROVAL: '1',
        GITLAB_CI: 'true',
        CI_PIPELINE_ID: '3139139525',
        CI_JOB_ID: '18539153590',
      },
    },
  }
}

test('writes only the pinned one-target Xcode approval into a build-private home', (t) => {
  const { options } = macroFixture(t)
  options.env = { ...options.env, HOME: '/login-home', GITLAB_TOKEN: 'never-pass-to-build' }
  let scopedHome
  assert.throws(
    () =>
      buildAndStageMlxRuntime({
        ...options,
        execute: (args, _cwd, child) => {
          scopedHome = child.HOME
          assert.notEqual(scopedHome, options.env.HOME)
          assert.equal(child.CFFIXED_USER_HOME, scopedHome)
          assert.equal(child.TMPDIR, join(scopedHome, 'tmp'))
          assert.equal(child.GITLAB_TOKEN, undefined)
          assert.ok(args.includes('-onlyUsePackageVersionsFromResolvedFile'))
          assert.ok(!args.some((arg) => /skip.*validation/i.test(arg)))
          const approval = join(
            scopedHome,
            'Library',
            'org.swift.swiftpm',
            'security',
            'macros.json'
          )
          assert.deepEqual(JSON.parse(readFileSync(approval, 'utf8')), [
            {
              packageIdentity: 'mlx-swift-lm',
              targetName: 'MLXHuggingFaceMacros',
              fingerprint: '6352907543270ae9c61fcaf59cb3e07b0b989ea1',
            },
          ])
          if (process.platform !== 'win32') assert.equal(statSync(approval).mode & 0o777, 0o600)
          throw new Error('simulated build error')
        },
      }),
    /simulated build error/
  )
  assert.ok(scopedHome)
  assert.equal(existsSync(scopedHome), false)
})

const refuseXcode = () => assert.fail('unreviewed build must not invoke Xcode')

test('macro approval fails closed for an unreviewed lock or unverified job context', (t) => {
  const { options, lockPath } = macroFixture(t)
  assert.throws(
    () =>
      buildAndStageMlxRuntime({
        ...options,
        env: { ...options.env, CI_JOB_ID: 'invalid' },
        execute: refuseXcode,
      }),
    /requires an opted-in CI build/
  )
  const changed = readFileSync(lockPath, 'utf8').replace(
    '79e4b74a295b6eb74a8b585e3a39d29e70c1dbd1',
    '0'.repeat(40)
  )
  writeFileSync(lockPath, changed)
  assert.throws(
    () => buildAndStageMlxRuntime({ ...options, execute: refuseXcode }),
    /requires the exact reviewed Swift lock/
  )
})

test('macro approval accepts the self-hosted Mac Xcode 27.2', (t) => {
  const { options } = macroFixture(t)
  assert.throws(
    () =>
      buildAndStageMlxRuntime({
        ...options,
        xcodeVersion: () => 'Xcode 27.2\nBuild version 27B52\n',
        execute: () => {
          throw new Error('simulated build error')
        },
      }),
    /simulated build error/
  )
})

test('macro approval refuses an unreviewed Xcode toolchain before compile', (t) => {
  const { options } = macroFixture(t)
  assert.throws(
    () =>
      buildAndStageMlxRuntime({
        ...options,
        xcodeVersion: () => 'Xcode 27.0\nBuild version 18A100\n',
        execute: () => assert.fail('unreviewed toolchain must not build'),
      }),
    /requires reviewed Xcode 26[.]6 or 27[.]2/
  )
})
