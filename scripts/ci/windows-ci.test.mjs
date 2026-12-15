import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { EventEmitter } from 'node:events'
import { PassThrough } from 'node:stream'

import { WINDOWS_CI_ARTIFACT_NAMES, runWindowsCi, runWindowsCommand } from './windows-ci.mjs'

async function fixture(t) {
  const root = await mkdtemp(join(tmpdir(), 'cortana-windows-ci-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  return root
}

function successfulRunner(root, calls) {
  const runtime = join(root, 'target', 'release', 'cortana.exe')
  return {
    runtime,
    runCommand: async (request) => {
      calls.push(request)
      if (request.name === 'build-runtime') {
        await mkdir(join(root, 'target', 'release'), { recursive: true })
        await writeFile(runtime, 'synthetic Cortana runtime')
        return {
          status: 0,
          stdout: `${JSON.stringify({
            reason: 'compiler-artifact',
            target: { name: 'cortana', kind: ['bin'] },
            executable: runtime,
          })}\n`,
        }
      }
      if (request.name === 'desktop-stable-build') {
        const artifacts = join(root, 'apps', 'desktop-electrobun', 'artifacts')
        await mkdir(artifacts, { recursive: true })
        await writeFile(join(artifacts, WINDOWS_CI_ARTIFACT_NAMES[0]), 'synthetic setup zip')
        await writeFile(join(artifacts, WINDOWS_CI_ARTIFACT_NAMES[1]), 'synthetic update archive')
      }
      return { status: 0, stdout: '' }
    },
  }
}

test('rejects unsupported hosts and non-CI runs before invoking commands', async (t) => {
  const root = await fixture(t)
  for (const options of [
    { platform: 'darwin', arch: 'x64', env: { CI: 'true' } },
    { platform: 'win32', arch: 'arm64', env: { CI: 'true' } },
    { platform: 'win32', arch: 'x64', env: { CI: 'false' } },
  ]) {
    let called = false
    await assert.rejects(
      runWindowsCi({
        root,
        ...options,
        runCommand: async () => {
          called = true
          return { status: 0 }
        },
      }),
      /Windows x64 CI only/
    )
    assert.equal(called, false)
  }
})

test('runs the Windows qualification sequence and records stable package hashes', async (t) => {
  const root = await fixture(t)
  const calls = []
  const { runtime, runCommand } = successfulRunner(root, calls)
  let now = 0
  const report = await runWindowsCi({
    root,
    platform: 'win32',
    arch: 'x64',
    env: { CI: 'true' },
    runCommand,
    now: () => (now += 125),
    onProgress: () => {},
  })

  assert.deepEqual(
    calls.map(({ name }) => name),
    [
      'javascript-dependencies',
      'python-dependencies',
      'rust-tests',
      'rust-clippy',
      'build-runtime',
      'desktop-core-tests',
      'desktop-core-clippy',
      'javascript-unit',
      'python-unit',
      'release-consistency',
      'desktop-stable-build',
      'desktop-stable-smoke',
    ]
  )
  for (const call of calls.filter(({ name }) => name.startsWith('desktop-core-'))) {
    assert.equal(call.env.CORTANA_TEST_RUNTIME, runtime)
  }
  assert.equal(
    calls.find(({ name }) => name === 'javascript-unit').args.includes('evaluation'),
    false
  )
  assert.equal(calls.find(({ name }) => name === 'javascript-unit').args.includes('build'), false)
  assert.equal(calls.at(-1).args.at(-1), '--environment=stable')
  assert.equal(report.passed, true)
  assert.equal(
    report.stages.every(({ durationMs }) => durationMs === 125),
    true
  )
  assert.equal(report.evidence, 'artifacts/windows-ci/windows-ci-evidence.json')
  assert.deepEqual(JSON.parse(await readFile(join(root, report.evidence), 'utf8')), report)
  for (const name of WINDOWS_CI_ARTIFACT_NAMES) {
    const copied = await readFile(join(root, 'artifacts', 'windows-ci', name), 'utf8')
    assert.match(copied, /^synthetic /)
  }
  assert.deepEqual(
    report.artifacts.map(({ name, sha256 }) => [name, sha256]),
    WINDOWS_CI_ARTIFACT_NAMES.map((name, index) => [
      name,
      createHash('sha256')
        .update(index === 0 ? 'synthetic setup zip' : 'synthetic update archive')
        .digest('hex'),
    ])
  )
})

test('stops after a failed stage and retains bounded stage evidence on the error', async (t) => {
  const root = await fixture(t)
  const calls = []
  const error = await runWindowsCi({
    root,
    platform: 'win32',
    arch: 'x64',
    env: { CI: 'true' },
    runCommand: async (request) => {
      calls.push(request)
      if (request.name === 'rust-clippy') return { status: 9, stdout: '' }
      return { status: 0, stdout: '' }
    },
    now: () => 500,
    onProgress: () => {},
  }).then(
    () => assert.fail('a failed stage must fail the qualification'),
    (caught) => caught
  )

  assert.match(error.message, /rust-clippy/)
  assert.equal(error.report.passed, false)
  assert.deepEqual(
    error.report.stages.map(({ name, status }) => [name, status]),
    [
      ['fresh-output-check', 'passed'],
      ['javascript-dependencies', 'passed'],
      ['python-dependencies', 'passed'],
      ['rust-tests', 'passed'],
      ['rust-clippy', 'failed'],
    ]
  )
  assert.deepEqual(error.report.failure, {
    stage: 'rust-clippy',
    reason: 'command returned nonzero',
  })
  assert.deepEqual(
    calls.map(({ name }) => name),
    ['javascript-dependencies', 'python-dependencies', 'rust-tests', 'rust-clippy']
  )
  assert.deepEqual(
    JSON.parse(await readFile(join(root, error.report.evidence), 'utf8')),
    error.report
  )
})

test('refuses to hash stale release artifacts from an earlier build', async (t) => {
  const root = await fixture(t)
  const artifacts = join(root, 'apps', 'desktop-electrobun', 'artifacts')
  await mkdir(artifacts, { recursive: true })
  await writeFile(join(artifacts, WINDOWS_CI_ARTIFACT_NAMES[0]), 'stale')
  let called = false
  await assert.rejects(
    runWindowsCi({
      root,
      platform: 'win32',
      arch: 'x64',
      env: { CI: 'true' },
      runCommand: async () => {
        called = true
        return { status: 0 }
      },
      onProgress: () => {},
    }),
    /fresh-output-check/
  )
  assert.equal(called, false)
  const evidence = JSON.parse(
    await readFile(join(root, 'artifacts', 'windows-ci', 'windows-ci-evidence.json'), 'utf8')
  )
  assert.deepEqual(evidence.failure, {
    stage: 'fresh-output-check',
    reason: 'Refusing stale Windows package artifacts; use a clean CI checkout.',
  })
})

test('installs locked JavaScript and Python dependencies before compiling', async (t) => {
  const root = await fixture(t)
  const calls = []
  const { runCommand } = successfulRunner(root, calls)
  await runWindowsCi({
    root,
    platform: 'win32',
    arch: 'x64',
    env: { CI: 'true' },
    runCommand,
    onProgress: () => {},
  })
  assert.deepEqual(
    calls.slice(0, 2).map(({ command, args }) => [command, args]),
    [
      ['bun', ['install', '--frozen-lockfile']],
      ['uv', ['sync', '--locked']],
    ]
  )
  for (const call of calls.filter(({ command, args }) => command === 'uv' && args[0] === 'run')) {
    assert.ok(call.args.includes('--locked'))
  }
})

test('a timed-out command settles when an exited launcher leaves inherited output pipes open', async () => {
  const child = new EventEmitter()
  child.pid = 123456
  child.exitCode = 0
  child.stdout = new PassThrough()
  child.stderr = new PassThrough()
  child.kill = () => false
  let expire
  const taskkill = []
  const pending = runWindowsCommand({
    command: 'synthetic-command',
    args: [],
    cwd: '.',
    env: {},
    spawnProcess: () => child,
    spawnSyncProcess: (command, args) => {
      taskkill.push([command, args])
      return { status: 1 }
    },
    setTimeoutFn: (callback) => {
      expire = callback
      return 42
    },
    clearTimeoutFn: () => {},
    onOutput: () => {},
  })
  expire()
  // The command must settle without a close event from inherited pipe holders.
  const result = await pending
  assert.equal(result.status, 124)
  assert.equal(result.timedOut, true)
  assert.deepEqual(taskkill, [['taskkill.exe', ['/PID', '123456', '/T', '/F']]])
  assert.equal(child.stdout.destroyed, true)
  assert.equal(child.stderr.destroyed, true)
})

test('interrupting qualification waits for the current command and records failed evidence', async (t) => {
  const root = await fixture(t)
  const controller = new AbortController()
  const started = Promise.withResolvers()
  const interrupted = Promise.withResolvers()
  const finished = Promise.withResolvers()
  const calls = []
  let nativeSettled = false
  const pending = runWindowsCi({
    root,
    platform: 'win32',
    arch: 'x64',
    env: { CI: 'true' },
    signal: controller.signal,
    onProgress: () => {},
    runCommand: (request) => {
      calls.push(request.name)
      request.signal.addEventListener('abort', () => interrupted.resolve(), { once: true })
      started.resolve()
      return finished.promise.then(() => {
        nativeSettled = true
        return { status: 0 }
      })
    },
  })
  const failed = assert.rejects(pending, /interrupted/)
  await started.promise
  controller.abort()
  await interrupted.promise
  assert.equal(nativeSettled, false)
  finished.resolve()
  await failed
  assert.equal(nativeSettled, true)
  assert.deepEqual(calls, ['javascript-dependencies'])
  const evidence = JSON.parse(
    await readFile(join(root, 'artifacts/windows-ci/windows-ci-evidence.json'), 'utf8')
  )
  assert.equal(evidence.passed, false)
  assert.deepEqual(evidence.failure, {
    stage: 'javascript-dependencies',
    reason: 'stage interrupted',
  })
  assert.equal(evidence.stages.at(-1).status, 'failed')
})

test('interrupting a native Windows command reaps its process before rejecting', async () => {
  const controller = new AbortController()
  const ready = Promise.withResolvers()
  let pid
  const kills = []
  const pending = runWindowsCommand({
    command: process.execPath,
    args: ['-e', 'process.stdout.write(String(process.pid) + "\\n"); setInterval(() => {}, 1000)'],
    cwd: '.',
    env: process.env,
    signal: controller.signal,
    timeout: 10_000,
    onOutput: (stream, chunk) => {
      if (stream === 'stdout') {
        pid = Number(chunk.toString().trim())
        ready.resolve()
      }
    },
    spawnSyncProcess: (_command, args) => {
      kills.push(args)
      process.kill(Number(args[1]), 'SIGKILL')
      return { status: 0 }
    },
  })
  const failed = assert.rejects(pending, /interrupted/)
  await ready.promise
  controller.abort()
  await failed
  assert.deepEqual(kills, [['/PID', String(pid), '/T', '/F']])
  assert.throws(() => process.kill(pid, 0), { code: 'ESRCH' })
})
