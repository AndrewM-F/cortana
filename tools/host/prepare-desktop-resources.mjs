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
import { fileURLToPath } from 'node:url'
import {
  copyPythonBootstrapResource,
  ensurePythonBootstrapArchiveEffect,
} from './runtime-bootstrap-resource.mjs'
import { Data, Effect } from 'effect'

const LOCK_WAIT_MS = 100
const LOCK_TIMEOUT_MS = 60_000
const LOCK_STALE_MS = 10 * 60_000

/** @param {number} milliseconds */
function sleep(milliseconds) {
  // Atomics.wait gives this short-lived build helper a synchronous sleep without
  // spawning another process or allowing a second writer into the swap window.
  const buffer = new SharedArrayBuffer(4)
  Atomics.wait(new Int32Array(buffer), 0, 0, milliseconds)
}

/** @param {string} lockPath @returns {Generator<number, () => void, void>} */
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

class DesktopResourceError extends Data.TaggedError('DesktopResourceError') {
  /** @param {string} message @param {unknown} [cause] */
  constructor(message, cause) {
    super({ message, cause })
  }
}

/** @template A @param {() => A} operation */
function resourceOperation(operation) {
  return Effect.try({
    try: operation,
    catch: (cause) =>
      cause instanceof DesktopResourceError
        ? cause
        : new DesktopResourceError(cause instanceof Error ? cause.message : String(cause), cause),
  })
}

/** @param {AbortSignal | undefined} signal */
function requireStaging(signal) {
  if (signal?.aborted) throw new DesktopResourceError('Desktop resource staging interrupted')
}

/** @param {string} lockPath @param {AbortSignal | undefined} signal @param {boolean} synchronous */
function lockEffect(lockPath, signal, synchronous) {
  return Effect.acquireRelease(
    Effect.gen(function* () {
      const attempts = lockAttempts(lockPath)
      while (true) {
        const next = yield* resourceOperation(() => {
          requireStaging(signal)
          return attempts.next()
        })
        if (next.done) return next.value
        if (synchronous) yield* Effect.sync(() => sleep(next.value))
        else yield* Effect.sleep(next.value)
      }
    }),
    (release) => Effect.sync(release),
    { interruptible: true }
  )
}

/** @param {string} root */
function resourceDestination(root) {
  // Electrobun copies these resources into the installed app bundle.
  const destination = resolve(root, 'apps/desktop-electrobun/build/cortana-connectors')
  mkdirSync(dirname(destination), { recursive: true })
  return destination
}

/**
 * @typedef {{renameDirectory?: typeof renameSync, bootstrapArchive?: string,
 * bootstrapPlatform?: string, bootstrapArch?: string, signal?: AbortSignal}} ResourceOptions
 */

/** @param {string} root @param {string} destination @param {ResourceOptions} options */
function materializeResourcesEffect(
  root,
  destination,
  {
    renameDirectory = renameSync,
    bootstrapArchive,
    bootstrapPlatform = process.platform,
    bootstrapArch = process.arch,
    signal,
  }
) {
  return Effect.scoped(
    Effect.gen(function* () {
      const source = resolve(root, 'src/cortana')
      const parent = dirname(destination)
      yield* resourceOperation(() => requireStaging(signal))
      const staging = yield* Effect.acquireRelease(
        resourceOperation(() => mkdtempSync(join(parent, '.cortana-connectors.staging-'))),
        (directory) => Effect.sync(() => rmSync(directory, { recursive: true, force: true }))
      )
      yield* resourceOperation(() =>
        writeFileSync(
          resolve(staging, '.gitkeep'),
          '# Generated connector resources are prepared before desktop builds.\n'
        )
      )
      for (const name of ['pyproject.toml', 'README.md', 'LICENSE'])
        yield* resourceOperation(() => cpSync(resolve(root, name), resolve(staging, name)))
      yield* resourceOperation(() =>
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
              throw new DesktopResourceError(
                'Connector resources must contain regular files and directories'
              )
            return true
          },
        })
      )
      for (const relative of [
        'distributions-v1.json',
        ...['cpu', 'cuda', 'rocm'].flatMap((backend) => [
          `${backend}/pyproject.toml`,
          `${backend}/uv.lock`,
        ]),
      ]) {
        yield* resourceOperation(() => {
          const input = resolve(root, 'packaging/runtimes/python', relative)
          const metadata = lstatSync(input)
          if (!metadata.isFile() || metadata.isSymbolicLink() || metadata.size > 8 * 1024 * 1024)
            throw new DesktopResourceError('Runtime profiles must be bounded regular files')
          const output = resolve(staging, 'runtime-profiles', relative)
          mkdirSync(dirname(output), { recursive: true })
          cpSync(input, output)
        })
      }
      if (bootstrapArchive) {
        yield* resourceOperation(() =>
          copyPythonBootstrapResource(
            root,
            staging,
            bootstrapArchive,
            bootstrapPlatform,
            bootstrapArch
          )
        )
      }
      yield* resourceOperation(() => chmodSync(staging, 0o755))
      // Both renames and rollback form one native transaction under the owned lock.
      yield* resourceOperation(() => {
        requireStaging(signal)
        let previous
        try {
          if (existsSync(destination)) {
            previous = `${destination}.previous-${process.pid}-${Date.now()}`
            renameDirectory(destination, previous)
          }
          renameDirectory(staging, destination)
          if (previous) rmSync(previous, { recursive: true, force: true })
        } catch (error) {
          if (previous && !existsSync(destination) && existsSync(previous))
            renameDirectory(previous, destination)
          throw error
        }
      })
      yield* Effect.sync(() => console.log(`Prepared desktop connector resources: ${destination}`))
      return destination
    })
  )
}

/** @param {string} root @param {ResourceOptions} options @param {boolean} synchronous */
function prepareResourcesEffect(root, options, synchronous) {
  return Effect.scoped(
    Effect.gen(function* () {
      yield* resourceOperation(() => requireStaging(options.signal))
      const destination = yield* resourceOperation(() => resourceDestination(root))
      yield* lockEffect(`${destination}.lock`, options.signal, synchronous)
      return yield* materializeResourcesEffect(root, destination, options)
    })
  )
}

/** @param {string} [root] @param {ResourceOptions} [options] */
export function prepareResources(
  root = resolve(dirname(fileURLToPath(import.meta.url)), '../..'),
  options = {}
) {
  return Effect.runSync(prepareResourcesEffect(root, options, true))
}

/** @param {string} [root] @param {import('./runtime-bootstrap-resource.mjs').BootstrapOptions & ResourceOptions} [options] */
export async function prepareBundledResources(
  root = resolve(dirname(fileURLToPath(import.meta.url)), '../..'),
  options = {}
) {
  const program = Effect.gen(function* () {
    yield* resourceOperation(() => requireStaging(options.signal))
    const bootstrapArchive = yield* ensurePythonBootstrapArchiveEffect(root, options)
    return yield* prepareResourcesEffect(
      root,
      {
        ...options,
        bootstrapArchive,
        bootstrapPlatform: options.platform,
        bootstrapArch: options.arch,
      },
      false
    )
  })
  try {
    return await Effect.runPromise(program, { signal: options.signal })
  } catch (error) {
    if (options.signal?.aborted)
      throw new DesktopResourceError('Desktop resource staging interrupted', error)
    throw error
  }
}
