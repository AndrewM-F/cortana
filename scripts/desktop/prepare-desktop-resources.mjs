#!/usr/bin/env node

import {
  cpSync,
  chmodSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'
import {
  copyPythonBootstrapResource,
  ensurePythonBootstrapArchive,
} from './runtime-bootstrap-resource.mjs'

const LOCK_WAIT_MS = 100
const LOCK_TIMEOUT_MS = 60_000
const LOCK_STALE_MS = 10 * 60_000

function sleep(milliseconds) {
  // Atomics.wait gives this short-lived build helper a synchronous sleep without
  // spawning another process or allowing a second writer into the swap window.
  const buffer = new SharedArrayBuffer(4)
  Atomics.wait(new Int32Array(buffer), 0, 0, milliseconds)
}

function* lockAttempts(lockPath) {
  const startedAt = Date.now()
  while (true) {
    try {
      mkdirSync(lockPath)
      writeFileSync(join(lockPath, 'owner'), `${process.pid}\n`, { flag: 'wx' })
      return () => rmSync(lockPath, { recursive: true, force: true })
    } catch (error) {
      // A process killed during a build must not strand every later desktop
      // check forever. Only reclaim a lock whose directory is demonstrably old.
      if (existsSync(lockPath)) {
        try {
          if (Date.now() - statSync(lockPath).mtimeMs > LOCK_STALE_MS) {
            rmSync(lockPath, { recursive: true, force: true })
            continue
          }
        } catch {
          // Another writer may be completing its swap; continue waiting.
        }
      }
      if (Date.now() - startedAt >= LOCK_TIMEOUT_MS) {
        throw new Error(`Timed out waiting for desktop resource lock: ${lockPath}`, {
          cause: error,
        })
      }
      yield LOCK_WAIT_MS
    }
  }
}

function requireStaging(signal) {
  if (signal?.aborted) throw new Error('Desktop resource staging interrupted')
}

function acquireLock(lockPath) {
  const attempts = lockAttempts(lockPath)
  while (true) {
    const next = attempts.next()
    if (next.done) return next.value
    sleep(next.value)
  }
}

async function acquireInterruptibleLock(lockPath, signal) {
  const attempts = lockAttempts(lockPath)
  while (true) {
    requireStaging(signal)
    const next = attempts.next()
    if (next.done) return next.value
    try {
      await delay(next.value, undefined, { signal })
    } catch (error) {
      requireStaging(signal)
      throw error
    }
  }
}

function resourceDestination(root) {
  // Electrobun copies these resources into the installed app bundle.
  const destination = resolve(root, 'apps/desktop-electrobun/build/cortana-connectors')
  mkdirSync(dirname(destination), { recursive: true })
  return destination
}

export function prepareResources(
  root = resolve(dirname(fileURLToPath(import.meta.url)), '../..'),
  options = {}
) {
  const destination = resourceDestination(root)
  return materializeResources(root, destination, acquireLock(`${destination}.lock`), options)
}

function materializeResources(
  root,
  destination,
  releaseLock,
  {
    renameDirectory = renameSync,
    bootstrapArchive,
    bootstrapPlatform = process.platform,
    bootstrapArch = process.arch,
    signal,
  }
) {
  const source = resolve(root, 'src/cortana')
  const parent = dirname(destination)
  let staging = null
  let previous = null

  try {
    requireStaging(signal)
    staging = mkdtempSync(join(parent, '.cortana-connectors.staging-'))
    writeFileSync(
      resolve(staging, '.gitkeep'),
      '# Generated connector resources are prepared before desktop builds.\n'
    )
    cpSync(resolve(root, 'pyproject.toml'), resolve(staging, 'pyproject.toml'))
    cpSync(resolve(root, 'README.md'), resolve(staging, 'README.md'))
    cpSync(resolve(root, 'LICENSE'), resolve(staging, 'LICENSE'))
    cpSync(source, resolve(staging, 'src/cortana'), {
      recursive: true,
      filter: (path) => {
        const normalized = path.replaceAll('\\', '/')
        if (
          normalized.endsWith('/__pycache__') ||
          normalized.includes('/__pycache__/') ||
          normalized.endsWith('.pyc')
        )
          return false
        const metadata = lstatSync(path)
        if (metadata.isSymbolicLink() || (!metadata.isFile() && !metadata.isDirectory()))
          throw new Error('Connector resources must contain regular files and directories')
        return true
      },
    })
    for (const relative of [
      'distributions-v1.json',
      ...['cpu', 'cuda', 'rocm'].flatMap((backend) => [
        `${backend}/pyproject.toml`,
        `${backend}/uv.lock`,
      ]),
    ]) {
      const input = resolve(root, 'packaging/runtimes/python', relative)
      const metadata = lstatSync(input)
      if (!metadata.isFile() || metadata.isSymbolicLink() || metadata.size > 8 * 1024 * 1024)
        throw new Error('Runtime profiles must be bounded regular files')
      const output = resolve(staging, 'runtime-profiles', relative)
      mkdirSync(dirname(output), { recursive: true })
      cpSync(input, output)
    }

    if (bootstrapArchive) {
      copyPythonBootstrapResource(root, staging, bootstrapArchive, bootstrapPlatform, bootstrapArch)
    }
    chmodSync(staging, 0o755)

    // Swap only fully materialized trees. The lock serializes the brief rename
    // window so parallel desktop builds can never observe a deleted or partial
    // connector directory.
    if (existsSync(destination)) {
      previous = `${destination}.previous-${process.pid}-${Date.now()}`
      renameDirectory(destination, previous)
    }
    renameDirectory(staging, destination)
    staging = null
    if (previous) rmSync(previous, { recursive: true, force: true })
    console.log(`Prepared desktop connector resources: ${destination}`)
    return destination
  } catch (error) {
    if (staging) rmSync(staging, { recursive: true, force: true })
    // If the new tree could not be installed, restore the last known-good tree.
    if (previous && !existsSync(destination) && existsSync(previous)) {
      renameDirectory(previous, destination)
      previous = null
    }
    throw error
  } finally {
    releaseLock()
  }
}

export async function prepareBundledResources(
  root = resolve(dirname(fileURLToPath(import.meta.url)), '../..'),
  options = {}
) {
  requireStaging(options.signal)
  const bootstrapArchive = await ensurePythonBootstrapArchive(root, options)
  requireStaging(options.signal)
  const destination = resourceDestination(root)
  const releaseLock = await acquireInterruptibleLock(`${destination}.lock`, options.signal)
  return materializeResources(root, destination, releaseLock, {
    bootstrapArchive,
    bootstrapPlatform: options.platform,
    bootstrapArch: options.arch,
    signal: options.signal,
  })
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2)
  if (args.length === 1 && args[0] === '--with-python-bootstrap') await prepareBundledResources()
  else if (args.length === 0) prepareResources()
  else throw new Error('Unknown resource preparation arguments')
}
