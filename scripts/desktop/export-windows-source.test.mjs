import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { EventEmitter } from 'node:events'
import { lstat, mkdtemp, readFile, realpath, rm, symlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { PassThrough } from 'node:stream'
import test from 'node:test'

import { exportWindowsSource, parseArguments, runGit } from './export-windows-source.mjs'

const expectedSha = 'a'.repeat(40)
const bundleBytes = Buffer.from('synthetic source bundle')

async function fixture(t) {
  const root = await mkdtemp(join(tmpdir(), 'cortana-windows-source-'))
  const sourceDirectory = join(root, 'source')
  const outputDirectory = join(root, 'artifacts', 'windows-ci')
  await import('node:fs/promises').then(({ mkdir }) => mkdir(sourceDirectory))
  t.after(() => rm(root, { recursive: true, force: true }))
  return { root, sourceDirectory, outputDirectory }
}

function bundleRunner(calls, bytes = bundleBytes) {
  return async (command, args, options) => {
    calls.push({ command, args, options })
    if (args[0] === 'rev-parse') return { status: 0, stdout: `${expectedSha}\n` }
    if (args[0] === 'bundle' && args[1] === 'create') {
      await writeFile(args[2], bytes)
      return { status: 0, stdout: '' }
    }
    if (args[0] === 'bundle' && args[1] === 'verify') return { status: 0, stdout: '' }
    throw new Error(`unexpected git arguments: ${args.join(' ')}`)
  }
}

test('exports a verified full-history bundle, restore helper, and hash receipt', async (t) => {
  const { sourceDirectory, outputDirectory } = await fixture(t)
  const calls = []
  const receipt = await exportWindowsSource({
    sourceDirectory,
    outputDirectory,
    expectedSha,
    runGit: bundleRunner(calls),
  })

  assert.deepEqual(
    calls.map(({ args }) => args.map((arg) => (arg === outputDirectory ? '<output>' : arg))),
    [
      ['rev-parse', 'HEAD'],
      ['bundle', 'create', calls[1].args[2], 'HEAD'],
      ['bundle', 'verify', calls[2].args[2]],
    ]
  )
  const canonicalSourceDirectory = await realpath(sourceDirectory)
  assert.equal(
    calls.every(
      ({ command, options }) => command === 'git' && options.cwd === canonicalSourceDirectory
    ),
    true
  )
  assert.equal(receipt.contract, 'cortana.ci-source.v1')
  assert.equal(receipt.source_sha, expectedSha)
  assert.equal(receipt.archive_bytes, bundleBytes.length)
  assert.equal(receipt.archive_sha256, createHash('sha256').update(bundleBytes).digest('hex'))
  assert.match(receipt.restore_sha256, /^[0-9a-f]{64}$/)
  assert.deepEqual(
    JSON.parse(await readFile(join(outputDirectory, 'receipt.json'), 'utf8')),
    receipt
  )
  assert.deepEqual(await readFile(join(outputDirectory, 'source.bundle')), bundleBytes)
  assert.equal((await lstat(join(outputDirectory, 'restore.ps1'))).isFile(), true)
})

test('refuses a source checkout whose HEAD differs from the requested commit', async (t) => {
  const { sourceDirectory, outputDirectory } = await fixture(t)
  let createdBundle = false
  const calls = []
  const gitRunner = bundleRunner(calls)
  const error = await exportWindowsSource({
    sourceDirectory,
    outputDirectory,
    expectedSha: 'b'.repeat(40),
    runGit: async (...args) => {
      if (args[1][0] === 'bundle') createdBundle = true
      return gitRunner(...args)
    },
  }).then(
    () => assert.fail('mismatched source revision must fail'),
    (caught) => caught
  )

  assert.match(error.message, /source HEAD does not match/i)
  assert.equal(createdBundle, false)
  await assert.rejects(lstat(outputDirectory), { code: 'ENOENT' })
})

test('refuses an output parent that resolves inside the source checkout', async (t) => {
  const { root, sourceDirectory } = await fixture(t)
  const linkedParent = join(root, 'linked-parent')
  await symlink(sourceDirectory, linkedParent, 'dir')
  const calls = []
  await assert.rejects(
    exportWindowsSource({
      sourceDirectory,
      outputDirectory: join(linkedParent, 'artifacts', 'windows-ci'),
      expectedSha,
      runGit: bundleRunner(calls),
    }),
    /outside the source checkout/
  )
  assert.equal(calls.length, 0)
  await assert.rejects(lstat(join(sourceDirectory, 'artifacts')), { code: 'ENOENT' })
})

test('rejects a bundle above the configured byte ceiling and publishes no partial export', async (t) => {
  const { sourceDirectory, outputDirectory } = await fixture(t)
  const calls = []
  const error = await exportWindowsSource({
    sourceDirectory,
    outputDirectory,
    expectedSha,
    maxBundleBytes: bundleBytes.length - 1,
    runGit: bundleRunner(calls),
  }).then(
    () => assert.fail('oversized source bundle must fail'),
    (caught) => caught
  )

  assert.match(error.message, /bundle exceeded maximum/)
  await assert.rejects(lstat(outputDirectory), { code: 'ENOENT' })
})

test('refuses to overwrite a pre-existing artifact directory', async (t) => {
  const { sourceDirectory, outputDirectory } = await fixture(t)
  const { mkdir } = await import('node:fs/promises')
  await mkdir(outputDirectory, { recursive: true })
  let called = false

  await assert.rejects(
    exportWindowsSource({
      sourceDirectory,
      outputDirectory,
      expectedSha,
      runGit: async () => {
        called = true
        return { status: 0, stdout: expectedSha }
      },
    }),
    /already exists/
  )
  assert.equal(called, false)
})

test('parses the CI root, output, and expected revision without shell command assembly', () => {
  assert.deepEqual(
    parseArguments([
      '--root',
      '/workspace/cortana',
      '--output',
      '/tmp/windows-source',
      '--expected-sha',
      expectedSha,
    ]),
    {
      sourceDirectory: '/workspace/cortana',
      outputDirectory: '/tmp/windows-source',
      expectedSha,
    }
  )
  assert.throws(
    () =>
      parseArguments([
        '--root',
        '/workspace/cortana',
        '--root',
        '/tmp/other',
        '--output',
        '/tmp/out',
        '--expected-sha',
        expectedSha,
      ]),
    /duplicate value/
  )
})

test('kills the Linux process group and settles when an inherited pipe never closes', async () => {
  const child = new EventEmitter()
  child.pid = 73129
  child.stdout = new PassThrough()
  child.stderr = new PassThrough()
  child.kill = () => {
    throw new Error('the process group signal should be used')
  }
  const spawnOptions = []
  const groupSignals = []
  let liveGroup = true
  const error = await runGit('git-fixture', ['bundle', 'create'], {
    cwd: '/tmp',
    timeoutMs: 5,
    terminateGraceMs: 5,
    platform: 'linux',
    spawnProcess: (_command, _args, options) => {
      spawnOptions.push(options)
      return child
    },
    groupHasLiveMembers: async (pid) => {
      assert.equal(pid, child.pid)
      return liveGroup
    },
    killProcessGroup: (pid, signal) => {
      groupSignals.push({ pid, signal })
      assert.equal(signal, 'SIGKILL')
      liveGroup = false
      child.emit('exit', null, signal)
      return true
    },
  }).then(
    () => assert.fail('a timed out Git command must fail'),
    (caught) => caught
  )

  assert.match(error.message, /timed out/)
  assert.equal(spawnOptions[0].detached, true)
  assert.deepEqual(groupSignals, [{ pid: -child.pid, signal: 'SIGKILL' }])
  assert.equal(liveGroup, false)
  assert.equal(child.stdout.destroyed, true)
  assert.equal(child.stderr.destroyed, true)
})
