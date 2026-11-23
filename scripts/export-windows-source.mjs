#!/usr/bin/env node

import { createHash } from 'node:crypto'
import { createReadStream } from 'node:fs'
import { copyFile, lstat, mkdir, mkdtemp, realpath, rename, rm, writeFile } from 'node:fs/promises'
import { spawn } from 'node:child_process'
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const SCRIPT_DIRECTORY = dirname(fileURLToPath(import.meta.url))
const RESTORE_SCRIPT = join(SCRIPT_DIRECTORY, 'restore-windows-source.ps1')
const MAX_BUNDLE_BYTES = 512 * 1024 * 1024
const MAX_RESTORE_SCRIPT_BYTES = 128 * 1024
const MAX_RECEIPT_BYTES = 4096
const COMMAND_TIMEOUT_MS = 10 * 60_000
const MAX_COMMAND_OUTPUT_BYTES = 64 * 1024
const RECEIPT_CONTRACT = 'cortana.ci-source.v1'

function appendTail(current, chunk) {
  const next = Buffer.concat([current, chunk])
  return next.length > MAX_COMMAND_OUTPUT_BYTES
    ? next.subarray(next.length - MAX_COMMAND_OUTPUT_BYTES)
    : next
}

export async function runGit(
  command,
  args,
  {
    cwd,
    timeoutMs = COMMAND_TIMEOUT_MS,
    outputPath,
    maxOutputBytes,
    terminateGraceMs = 1000,
    platform = process.platform,
    spawnProcess = spawn,
    killProcessGroup = process.kill,
  }
) {
  return new Promise((resolveResult, rejectResult) => {
    let child
    try {
      child = spawnProcess(command, args, {
        cwd,
        shell: false,
        windowsHide: true,
        detached: platform === 'linux',
        stdio: ['ignore', 'pipe', 'pipe'],
      })
    } catch {
      rejectResult(new Error('Could not start Git for Windows source export.'))
      return
    }

    let stdout = Buffer.alloc(0)
    let stderr = Buffer.alloc(0)
    let failure
    let settled = false
    let timer
    let sizeWatch
    let terminationTimer
    const finish = (error, result) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      clearInterval(sizeWatch)
      clearTimeout(terminationTimer)
      if (error) rejectResult(error)
      else resolveResult(result)
    }
    const terminate = (error) => {
      if (settled || failure) return
      failure = error
      let groupSignaled = false
      if (platform === 'linux' && child.pid) {
        try {
          killProcessGroup(-child.pid, 'SIGKILL')
          groupSignaled = true
        } catch {
          // Fall back to the direct child if the process group is already gone.
        }
      }
      if (!groupSignaled) {
        try {
          child.kill('SIGKILL')
        } catch {
          // The bounded settlement timer below still closes inherited pipes.
        }
      }
      terminationTimer = setTimeout(() => {
        child.stdout?.destroy()
        child.stderr?.destroy()
        finish(failure)
      }, terminateGraceMs)
    }
    sizeWatch =
      outputPath && maxOutputBytes
        ? setInterval(async () => {
            if (settled) return
            try {
              const info = await lstat(outputPath)
              if (settled) return
              if (info.size > maxOutputBytes) {
                terminate(new Error(`Git bundle exceeded maximum ${maxOutputBytes}-byte size.`))
              }
            } catch (error) {
              if (settled) return
              if (error.code !== 'ENOENT')
                terminate(new Error('Could not inspect the growing Git bundle.'))
            }
          }, 100)
        : undefined
    timer = setTimeout(() => terminate(new Error('Git source export timed out.')), timeoutMs)

    child.stdout.on('data', (chunk) => {
      stdout = appendTail(stdout, chunk)
    })
    child.stderr.on('data', (chunk) => {
      stderr = appendTail(stderr, chunk)
    })
    child.once('error', () => finish(new Error('Git source export process failed to start.')))
    child.once('close', (code) => {
      if (failure) return finish(failure)
      if (code !== 0) {
        return finish(new Error('Git source export command failed.'))
      }
      finish(undefined, { status: 0, stdout: stdout.toString('utf8') })
    })
  })
}

async function hashFile(path) {
  const hash = createHash('sha256')
  for await (const chunk of createReadStream(path)) hash.update(chunk)
  return hash.digest('hex')
}

async function requirePlainFile(path, maximumBytes) {
  const info = await lstat(path).catch(() => null)
  if (
    !info ||
    !info.isFile() ||
    info.isSymbolicLink() ||
    info.size < 1 ||
    info.size > maximumBytes
  ) {
    throw new Error('A Windows source transport file is missing or outside its size limit.')
  }
  return info
}

async function canonicalDirectory(path) {
  const info = await lstat(path).catch((error) => {
    if (error.code === 'ENOENT') return null
    throw error
  })
  if (info) {
    const canonical = await realpath(path)
    if (!(await lstat(canonical)).isDirectory()) {
      throw new Error('Windows source output parent must be a directory.')
    }
    return canonical
  }
  const parent = dirname(path)
  if (parent === path) throw new Error('Windows source output parent is unavailable.')
  return join(await canonicalDirectory(parent), basename(path))
}

export async function exportWindowsSource({
  sourceDirectory,
  outputDirectory,
  expectedSha,
  restoreScriptPath = RESTORE_SCRIPT,
  maxBundleBytes = MAX_BUNDLE_BYTES,
  runGit: gitRunner = runGit,
} = {}) {
  if (!/^[0-9a-f]{40}$/.test(expectedSha ?? '')) {
    throw new Error('Expected source revision must be a lowercase 40-character SHA-1.')
  }
  if (
    !Number.isSafeInteger(maxBundleBytes) ||
    maxBundleBytes < 1 ||
    maxBundleBytes > MAX_BUNDLE_BYTES
  ) {
    throw new Error('Git bundle byte limit must be between 1 byte and 512 MiB.')
  }

  const sourceInfo = await lstat(sourceDirectory).catch(() => null)
  if (!sourceInfo?.isDirectory() || sourceInfo.isSymbolicLink()) {
    throw new Error('Source checkout must be a plain directory.')
  }
  const sourceRoot = await realpath(sourceDirectory)
  const requestedTarget = resolve(outputDirectory)
  const parent = await canonicalDirectory(dirname(requestedTarget))
  const target = join(parent, basename(requestedTarget))
  const pathFromSource = relative(sourceRoot, target)
  if (
    !isAbsolute(pathFromSource) &&
    pathFromSource !== '..' &&
    !pathFromSource.startsWith(`..${sep}`)
  ) {
    throw new Error('Windows source output must be outside the source checkout.')
  }
  if (
    await lstat(target).then(
      () => true,
      (error) => error.code !== 'ENOENT'
    )
  ) {
    throw new Error('Windows source output directory already exists.')
  }

  const restoreInfo = await requirePlainFile(restoreScriptPath, MAX_RESTORE_SCRIPT_BYTES)
  await mkdir(parent, { recursive: true })
  const staging = await mkdtemp(join(parent, '.windows-source-export-'))
  try {
    const head = (await gitRunner('git', ['rev-parse', 'HEAD'], { cwd: sourceRoot })).stdout.trim()
    if (!/^[0-9a-f]{40}$/.test(head) || head !== expectedSha) {
      throw new Error('Source HEAD does not match the requested CircleCI revision.')
    }

    const bundlePath = join(staging, 'source.bundle')
    await gitRunner('git', ['bundle', 'create', bundlePath, 'HEAD'], {
      cwd: sourceRoot,
      outputPath: bundlePath,
      maxOutputBytes: maxBundleBytes,
    })
    const bundleInfo = await lstat(bundlePath).catch(() => null)
    if (!bundleInfo?.isFile() || bundleInfo.isSymbolicLink() || bundleInfo.size < 1) {
      throw new Error('Git bundle is missing or is not a regular file.')
    }
    if (bundleInfo.size > maxBundleBytes) {
      throw new Error(`Git bundle exceeded maximum ${maxBundleBytes}-byte size.`)
    }
    await gitRunner('git', ['bundle', 'verify', bundlePath], { cwd: sourceRoot })
    const restoreCopy = join(staging, 'restore.ps1')
    await copyFile(restoreScriptPath, restoreCopy)
    const receipt = {
      contract: RECEIPT_CONTRACT,
      source_sha: expectedSha,
      archive_sha256: await hashFile(bundlePath),
      archive_bytes: bundleInfo.size,
      restore_sha256: await hashFile(restoreCopy),
    }
    if (restoreInfo.size !== (await lstat(restoreCopy)).size) {
      throw new Error('Restore helper changed while creating the Windows source export.')
    }
    const receiptBytes = Buffer.from(`${JSON.stringify(receipt, null, 2)}\n`)
    if (receiptBytes.length > MAX_RECEIPT_BYTES)
      throw new Error('Windows source receipt exceeded its size limit.')
    await writeFile(join(staging, 'receipt.json'), receiptBytes, { flag: 'wx' })
    await rename(staging, target)
    return receipt
  } catch (error) {
    await rm(staging, { recursive: true, force: true })
    throw error
  }
}

export function parseArguments(argv) {
  const options = new Map()
  for (let index = 0; index < argv.length; index += 1) {
    const name = argv[index]
    if (!['--root', '--output', '--expected-sha'].includes(name)) {
      throw new Error(`Unknown Windows source export argument: ${name}`)
    }
    if (options.has(name) || !argv[index + 1] || argv[index + 1].startsWith('--')) {
      throw new Error(`Missing or duplicate value for ${name}.`)
    }
    options.set(name, argv[++index])
  }
  const sourceDirectory = options.get('--root')
  const outputDirectory = options.get('--output')
  const expectedSha = options.get('--expected-sha')
  if (!sourceDirectory || !outputDirectory || !expectedSha) {
    throw new Error('Required: --root, --output, and --expected-sha.')
  }
  return { sourceDirectory, outputDirectory, expectedSha }
}

async function main() {
  try {
    if (process.platform !== 'linux') throw new Error('Windows source export must run in Linux CI.')
    const receipt = await exportWindowsSource(parseArguments(process.argv.slice(2)))
    console.log(JSON.stringify(receipt))
  } catch (error) {
    console.error(error instanceof Error ? error.message : 'Windows source export failed.')
    process.exitCode = 1
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  await main()
}
