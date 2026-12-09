#!/usr/bin/env node

import { createHash } from 'node:crypto'
import { createReadStream } from 'node:fs'
import { copyFile, lstat, mkdir, writeFile } from 'node:fs/promises'
import { spawn, spawnSync } from 'node:child_process'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { performance } from 'node:perf_hooks'

const repositoryRoot = resolve(dirname(fileURLToPath(import.meta.url)), '../..')
const MAX_CAPTURE_BYTES = 2 * 1024 * 1024
const MAX_ARTIFACT_BYTES = 2 * 1024 * 1024 * 1024
const MAX_FAILURE_REASON_CHARS = 180

export const WINDOWS_CI_ARTIFACT_NAMES = Object.freeze([
  'win-x64-Cortana-Setup.zip',
  'stable-win-x64-Cortana.tar.zst',
])

const timeoutMs = Object.freeze({
  'javascript-dependencies': 15 * 60_000,
  'python-dependencies': 15 * 60_000,
  'rust-tests': 60 * 60_000,
  'rust-clippy': 45 * 60_000,
  'build-runtime': 45 * 60_000,
  'desktop-core-tests': 45 * 60_000,
  'desktop-core-clippy': 30 * 60_000,
  'javascript-unit': 30 * 60_000,
  'python-unit': 30 * 60_000,
  'release-consistency': 5 * 60_000,
  'desktop-stable-build': 90 * 60_000,
  'desktop-stable-smoke': 10 * 60_000,
})

class WindowsCiStageError extends Error {
  constructor(stage, report, reason = 'stage failed') {
    super(`Windows CI stage failed: ${stage}`)
    this.name = 'WindowsCiStageError'
    this.report = report
    this.stage = stage
    this.reason = reason.replace(/[\r\n\t]+/g, ' ').slice(0, MAX_FAILURE_REASON_CHARS)
  }
}

function appendTail(current, chunk) {
  const next = Buffer.concat([current, chunk])
  return next.length > MAX_CAPTURE_BYTES ? next.subarray(next.length - MAX_CAPTURE_BYTES) : next
}

function safeFailureReason(error) {
  const raw = error instanceof Error ? error.message : 'stage failed'
  return raw
    .replace(/(?:[A-Za-z]:)?[/\\](?:[^\s"']+[/\\])*[^\s"']+/g, '<path>')
    .replace(/[\r\n\t]+/g, ' ')
    .slice(0, MAX_FAILURE_REASON_CHARS)
}

/** Run one owned native command with a wall-clock limit and bounded captured output. */
export function runWindowsCommand({
  command,
  args,
  cwd,
  env,
  timeout = 60_000,
  onOutput = (stream, chunk) => process[stream].write(chunk),
  spawnProcess = spawn,
  spawnSyncProcess = spawnSync,
  setTimeoutFn = setTimeout,
  clearTimeoutFn = clearTimeout,
}) {
  return new Promise((resolveResult) => {
    let child
    try {
      child = spawnProcess(command, args, {
        cwd,
        env,
        windowsHide: true,
        stdio: ['ignore', 'pipe', 'pipe'],
      })
    } catch {
      resolveResult({ status: 127, stdout: '', stderr: '', timedOut: false })
      return
    }

    let stdout = Buffer.alloc(0)
    let stderr = Buffer.alloc(0)
    let settled = false
    let timedOut = false
    const finish = (status) => {
      if (settled) return
      settled = true
      clearTimeoutFn(timer)
      resolveResult({
        status,
        stdout: stdout.toString('utf8'),
        stderr: stderr.toString('utf8'),
        timedOut,
      })
    }
    const timer = setTimeoutFn(() => {
      if (settled) return
      timedOut = true
      const result = spawnSyncProcess('taskkill.exe', ['/PID', String(child.pid), '/T', '/F'], {
        stdio: 'ignore',
        timeout: 10_000,
        windowsHide: true,
      })
      if (result.error || result.status !== 0) child.kill()
      child.stdout?.destroy()
      child.stderr?.destroy()
      finish(124)
    }, timeout)

    child.stdout?.on('data', (chunk) => {
      stdout = appendTail(stdout, chunk)
      onOutput('stdout', chunk)
    })
    child.stderr?.on('data', (chunk) => {
      stderr = appendTail(stderr, chunk)
      onOutput('stderr', chunk)
    })
    child.once('error', () => finish(127))
    child.once('close', (code) => finish(timedOut ? 124 : (code ?? 1)))
  })
}

function cargoRuntimePath(stdout, root) {
  let executable
  for (const line of stdout.split(/\r?\n/)) {
    if (!line.startsWith('{')) continue
    let message
    try {
      message = JSON.parse(line)
    } catch {
      continue
    }
    if (
      message.reason === 'compiler-artifact' &&
      message.target?.name === 'cortana' &&
      message.target.kind?.includes('bin') &&
      typeof message.executable === 'string'
    ) {
      executable = message.executable
    }
  }
  if (!executable || !/\.exe$/i.test(executable)) {
    throw new Error('Cargo did not report the Windows cortana.exe runtime artifact.')
  }
  return resolve(root, executable)
}

async function assertRuntimeFile(path) {
  const metadata = await lstat(path)
  if (!metadata.isFile() || metadata.isSymbolicLink() || metadata.size === 0) {
    throw new Error('The built cortana.exe runtime is not a non-empty regular file.')
  }
}

async function assertFreshPackageOutputs(root) {
  const artifactDirectory = join(root, 'apps', 'desktop-electrobun', 'artifacts')
  const evidenceDirectory = join(root, 'artifacts', 'windows-ci')
  const expected = [
    ...WINDOWS_CI_ARTIFACT_NAMES.map((name) => join(artifactDirectory, name)),
    ...WINDOWS_CI_ARTIFACT_NAMES.map((name) => join(evidenceDirectory, name)),
    join(evidenceDirectory, 'windows-ci-evidence.json'),
  ]
  for (const path of expected) {
    try {
      await lstat(path)
    } catch (error) {
      if (error.code === 'ENOENT') continue
      throw new Error('Could not validate the Windows package output directory.', { cause: error })
    }
    throw new Error('Refusing stale Windows package artifacts; use a clean CI checkout.')
  }
}

async function hashPackageArtifacts(root) {
  const artifactDirectory = join(root, 'artifacts', 'windows-ci')
  const results = []
  for (const name of WINDOWS_CI_ARTIFACT_NAMES) {
    const path = join(artifactDirectory, name)
    const metadata = await lstat(path).catch(() => null)
    if (!metadata || !metadata.isFile() || metadata.isSymbolicLink() || metadata.size < 1) {
      throw new Error('The stable Windows package is missing a regular output artifact.')
    }
    if (metadata.size > MAX_ARTIFACT_BYTES) {
      throw new Error('A stable Windows package artifact exceeded the hash size limit.')
    }
    const hash = createHash('sha256')
    for await (const chunk of createReadStream(path)) hash.update(chunk)
    results.push({ name, bytes: metadata.size, sha256: hash.digest('hex') })
  }
  return results
}

async function copyPackageArtifacts(root) {
  const sourceDirectory = join(root, 'apps', 'desktop-electrobun', 'artifacts')
  const destinationDirectory = join(root, 'artifacts', 'windows-ci')
  await mkdir(destinationDirectory, { recursive: true })
  for (const name of WINDOWS_CI_ARTIFACT_NAMES) {
    await copyFile(join(sourceDirectory, name), join(destinationDirectory, name))
  }
}

function commandStage(name, command, args, environment = {}, timeout = timeoutMs[name]) {
  return { name, command, args, environment, timeout }
}

async function writeEvidence(root, report) {
  const path = join(root, 'artifacts', 'windows-ci', 'windows-ci-evidence.json')
  await mkdir(dirname(path), { recursive: true })
  await writeFile(path, `${JSON.stringify(report, null, 2)}\n`, { flag: 'wx' })
  return relative(root, path).replaceAll('\\', '/')
}

/**
 * Run the bounded native Windows x64 CI acceptance sequence. `runCommand` and
 * the platform values are injectable for synthetic tests; production defaults
 * are intentionally native-only and require CI=true.
 */
export async function runWindowsCi({
  root = repositoryRoot,
  platform = process.platform,
  arch = process.arch,
  env = process.env,
  runCommand = runWindowsCommand,
  now = () => performance.now(),
  onProgress = (message) => console.log(message),
} = {}) {
  if (platform !== 'win32' || arch !== 'x64' || env.CI !== 'true') {
    throw new Error('Windows x64 CI only: require win32, x64, and CI=true.')
  }

  const projectRoot = resolve(root)
  const report = {
    schema: 1,
    platform,
    arch,
    ci: true,
    passed: false,
    stages: [],
    artifacts: [],
  }
  report.evidence = 'artifacts/windows-ci/windows-ci-evidence.json'

  const runStage = async (name, action) => {
    const started = now()
    const stage = { name, status: 'running', durationMs: 0 }
    report.stages.push(stage)
    onProgress(`[windows-ci] starting ${name}`)
    try {
      const value = await action()
      stage.status = 'passed'
      stage.durationMs = Math.max(0, Math.round(now() - started))
      onProgress(`[windows-ci] passed ${name} (${(stage.durationMs / 1000).toFixed(2)}s)`)
      return value
    } catch (error) {
      stage.status = 'failed'
      stage.durationMs = Math.max(0, Math.round(now() - started))
      onProgress(`[windows-ci] failed ${name} (${(stage.durationMs / 1000).toFixed(2)}s)`)
      throw new WindowsCiStageError(name, report, safeFailureReason(error))
    }
  }

  const execute = async (stage, stageEnv = env) => {
    const result = await runCommand({
      name: stage.name,
      command: stage.command,
      args: stage.args,
      cwd: projectRoot,
      env: stageEnv,
      timeout: stage.timeout,
    })
    if ((result.exitCode ?? result.status) !== 0) {
      throw new Error(result.timedOut ? 'command timed out' : 'command returned nonzero')
    }
    return result
  }

  try {
    await runStage('fresh-output-check', () => assertFreshPackageOutputs(projectRoot))
    await runStage('javascript-dependencies', () =>
      execute(commandStage('javascript-dependencies', 'bun', ['install', '--frozen-lockfile']))
    )
    await runStage('python-dependencies', () =>
      execute(commandStage('python-dependencies', 'uv', ['sync', '--locked']))
    )
    await runStage('rust-tests', () =>
      execute(
        commandStage('rust-tests', 'cargo', ['test', '--locked', '--workspace', '--all-targets'])
      )
    )
    await runStage('rust-clippy', () =>
      execute(
        commandStage('rust-clippy', 'cargo', [
          'clippy',
          '--locked',
          '--workspace',
          '--all-targets',
          '--',
          '-D',
          'warnings',
        ])
      )
    )

    const runtimeBuild = await runStage('build-runtime', () =>
      execute(
        commandStage('build-runtime', 'cargo', [
          'build',
          '--locked',
          '--bin',
          'cortana',
          '--release',
          '--message-format=json-render-diagnostics',
        ])
      )
    )
    const runtime = await runStage('runtime-artifact', () =>
      cargoRuntimePath(runtimeBuild.stdout ?? '', projectRoot)
    )
    await runStage('verify-runtime', () => assertRuntimeFile(runtime))
    const desktopEnv = { ...env, CORTANA_TEST_RUNTIME: runtime }

    await runStage('desktop-core-tests', () =>
      execute(
        commandStage('desktop-core-tests', 'cargo', [
          'test',
          '--locked',
          '--manifest-path',
          'apps/desktop/core/Cargo.toml',
          '--all-targets',
        ]),
        desktopEnv
      )
    )
    await runStage('desktop-core-clippy', () =>
      execute(
        commandStage('desktop-core-clippy', 'cargo', [
          'clippy',
          '--locked',
          '--manifest-path',
          'apps/desktop/core/Cargo.toml',
          '--all-targets',
          '--',
          '-D',
          'warnings',
        ]),
        desktopEnv
      )
    )

    await runStage('javascript-unit', () =>
      execute(commandStage('javascript-unit', 'bun', ['scripts/ci/run-js-tests.mjs']))
    )
    await runStage('python-unit', () =>
      execute(
        commandStage('python-unit', 'uv', [
          'run',
          '--locked',
          'pytest',
          '-m',
          'not integration and not smoke',
        ])
      )
    )
    await runStage('release-consistency', () =>
      execute(
        commandStage('release-consistency', 'uv', [
          'run',
          '--locked',
          'python',
          'scripts/release/check-release-consistency.py',
        ])
      )
    )

    await runStage('desktop-stable-build', () =>
      execute(
        commandStage('desktop-stable-build', 'bun', [
          'run',
          '--cwd',
          'apps/desktop-electrobun',
          'build:release',
        ])
      )
    )
    await runStage('desktop-stable-smoke', () =>
      execute(
        commandStage('desktop-stable-smoke', 'bun', [
          'apps/desktop-electrobun/scripts/smoke.ts',
          '--environment=stable',
        ])
      )
    )
    await runStage('artifact-copy', () => copyPackageArtifacts(projectRoot))
    await runStage('artifact-hashes', async () => {
      report.artifacts = await hashPackageArtifacts(projectRoot)
    })

    report.passed = true
    report.evidence = await writeEvidence(projectRoot, report)
    onProgress(`[windows-ci] evidence: ${report.evidence}`)
    onProgress(`[windows-ci] result: ${JSON.stringify(report)}`)
    return report
  } catch (error) {
    if (error instanceof WindowsCiStageError) {
      error.report.passed = false
      error.report.failure = { stage: error.stage, reason: error.reason }
      try {
        error.report.evidence = await writeEvidence(projectRoot, error.report)
      } catch {
        // A stale or inaccessible evidence path must not be overwritten.
      }
      onProgress(`[windows-ci] result: ${JSON.stringify(error.report)}`)
      throw error
    }
    const failure = new WindowsCiStageError(
      'evidence-write',
      report,
      'could not write evidence JSON'
    )
    failure.report.passed = false
    failure.report.failure = { stage: failure.stage, reason: failure.reason }
    try {
      failure.report.evidence = await writeEvidence(projectRoot, failure.report)
    } catch {
      // A stale or inaccessible evidence path must not be overwritten.
    }
    onProgress(`[windows-ci] result: ${JSON.stringify(report)}`)
    throw failure
  }
}

async function main() {
  try {
    await runWindowsCi()
  } catch (error) {
    console.error(error instanceof Error ? error.message : 'Windows CI qualification failed.')
    process.exitCode = 1
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  await main()
}
