import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { constants } from 'node:fs'
import { lstat, mkdtemp, open, readdir, rename, rm, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { Effect } from 'effect'
import { mlxHandoffContract as contract } from '../../scripts/release/mlx-handoff.ts'
import { hostNative, hostSync, runHostOperation } from './operation-effect.ts'
import { stageBuiltMlxRuntimeEffect } from './mlx-stage.ts'
import type { HostOperationFailure } from './operation-effect.ts'

type HandoffOptions = {
  root: string
  workspace: string
  env?: NodeJS.ProcessEnv
  host?: { platform: string; arch: string }
  signal?: AbortSignal
}
type InventoryEntry =
  | { path: string; directory: true }
  | { path: string; bytes: number; mode: number; sha256: string }

function visitFile(path: string, maxSize: number, retain: boolean) {
  return Effect.acquireUseRelease(
    hostNative(() => open(path, constants.O_RDONLY | constants.O_NONBLOCK | constants.O_NOFOLLOW)),
    (file) =>
      Effect.gen(function* () {
        const stat = yield* hostNative(() => file.stat())
        yield* hostSync(() => {
          if (!stat.isFile() || stat.nlink !== 1 || stat.size > maxSize || stat.mode & 0o7000)
            throw Error('Invalid MLX workspace file')
        })
        const hash = createHash('sha256')
        const buffer = Buffer.alloc(64 * 1024)
        const chunks: Buffer[] = []
        let remaining = stat.size
        while (true) {
          const { bytesRead } = yield* hostNative(() => file.read(buffer, 0, buffer.length, null))
          if (!bytesRead) break
          remaining -= bytesRead
          if (remaining < 0)
            return yield* hostSync(() => {
              throw Error('MLX workspace file grew')
            })
          const bytes = buffer.subarray(0, bytesRead)
          hash.update(bytes)
          if (retain) chunks.push(Buffer.from(bytes))
        }
        if (remaining !== 0)
          return yield* hostSync(() => {
            throw Error('MLX workspace file truncated')
          })
        const after = yield* hostNative(() => file.stat())
        if (
          after.size !== stat.size ||
          after.mtimeMs !== stat.mtimeMs ||
          after.ctimeMs !== stat.ctimeMs
        )
          return yield* hostSync(() => {
            throw Error('MLX workspace file changed')
          })
        return {
          bytes: stat.size,
          mode: stat.mode & 0o777,
          sha256: hash.digest('hex'),
          data: Buffer.concat(chunks),
        }
      }),
    (file) => Effect.promise(() => file.close())
  )
}

function inventory(root: string) {
  return Effect.gen(function* () {
    const list: InventoryEntry[] = []
    let bytes = 0
    let entries = 0
    const walk = (
      dir: string,
      prefix: string,
      depth: number
    ): Effect.Effect<void, HostOperationFailure> =>
      Effect.gen(function* () {
        const st = yield* hostNative(() => lstat(dir))
        if (!st.isDirectory() || st.isSymbolicLink() || st.mode & 0o7000 || depth > 16)
          return yield* hostSync(() => {
            throw Error('Invalid MLX workspace directory')
          })
        const names = (yield* hostNative(() => readdir(dir))).toSorted()
        for (const leaf of names) {
          if (++entries > contract.maxEntries || !contract.safeFilename.test(leaf))
            return yield* hostSync(() => {
              throw Error('Invalid MLX workspace inventory')
            })
          const key = prefix ? `${prefix}/${leaf}` : leaf
          const path = join(dir, leaf)
          const entry = yield* hostNative(() => lstat(path))
          if (entry.isDirectory()) {
            list.push({ path: key, directory: true })
            yield* walk(path, key, depth + 1)
          } else {
            if (!entry.isFile() || entry.isSymbolicLink())
              return yield* hostSync(() => {
                throw Error('Unexpected non-regular MLX workspace entry')
              })
            const item = yield* visitFile(path, contract.maxBytes - bytes, false)
            if (item.mode !== (key === 'mlx-embeddings' ? 0o755 : 0o644))
              return yield* hostSync(() => {
                throw Error('Unexpected MLX workspace executable or file mode')
              })
            bytes += item.bytes
            list.push({ path: key, bytes: item.bytes, mode: item.mode, sha256: item.sha256 })
          }
        }
      })
    yield* walk(root, '', 0)
    return list
  })
}

function handoffEffect(options: HandoffOptions, verb: 'seal' | 'verify') {
  const { root, workspace, env = process.env, host = process } = options
  return Effect.gen(function* () {
    const consumer = yield* hostSync(() => contract.identity(env, host))
    const producerJob = env.CORTANA_MLX_PREPARE_JOB_ID
    if (
      verb === 'verify' &&
      (!contract.positive.test(producerJob ?? '') || producerJob === consumer.job)
    )
      return yield* hostSync(() => {
        throw Error('MLX handoff requires the separate preparation job from the same pipeline')
      })
    const lock = yield* visitFile(join(root, contract.lockPath), 32 * 1024, false)
    if (lock.sha256 !== contract.lock)
      return yield* hostSync(() => {
        throw Error('MLX handoff requires the exact reviewed Swift lock')
      })
    if (verb === 'seal') {
      if ((yield* hostNative(() => readdir(workspace))).join(',') !== 'mlx')
        return yield* hostSync(() => {
          throw Error('Expected fresh MLX handoff workspace')
        })
      const proof = {
        schema: contract.schema,
        scope: consumer,
        inventory: yield* inventory(join(workspace, 'mlx')),
      }
      yield* hostNative(() =>
        writeFile(join(workspace, contract.receiptName), JSON.stringify(proof) + '\n', {
          flag: 'wx',
          mode: 0o600,
        })
      ).pipe(Effect.uninterruptible)
      return proof
    }
    const st = yield* hostNative(() => lstat(workspace))
    const names = yield* hostNative(() => readdir(workspace))
    if (
      !st.isDirectory() ||
      st.isSymbolicLink() ||
      names.toSorted().join(',') !== [contract.receiptName, 'mlx'].toSorted().join(',')
    )
      return yield* hostSync(() => {
        throw Error('Unexpected MLX handoff workspace layout')
      })
    const receipt = yield* visitFile(
      join(workspace, contract.receiptName),
      contract.maxManifest,
      true
    )
    const recorded = yield* hostSync(() => JSON.parse(receipt.data.toString('utf8')))
    const expected = {
      schema: contract.schema,
      scope: { ...consumer, job: producerJob },
      inventory: yield* inventory(join(workspace, 'mlx')),
    }
    yield* hostSync(() =>
      assert.deepEqual(recorded, expected, 'MLX workspace receipt or digest mismatch')
    )
    return expected
  })
}

export function runMlxHandoff(options: HandoffOptions & { verb: 'seal' | 'verify' }) {
  return runHostOperation(handoffEffect(options, options.verb), { signal: options.signal })
}

export function importMlxWorkspaceEffect(options: HandoffOptions & { sidecars: string }) {
  return Effect.gen(function* () {
    const expected = yield* handoffEffect(options, 'verify')
    yield* Effect.scoped(
      Effect.gen(function* () {
        const scratch = yield* Effect.acquireRelease(
          hostNative(() => mkdtemp(join(options.sidecars, '.mlx-verified-'))),
          (directory) => Effect.promise(() => rm(directory, { recursive: true, force: true }))
        )
        const incoming = join(options.workspace, 'mlx')
        yield* stageBuiltMlxRuntimeEffect({
          binaryDirectory: incoming,
          sidecarDirectory: scratch,
          contract: contract.stagingContract,
        })
        const staged = join(scratch, 'mlx')
        const actual = yield* inventory(staged)
        yield* hostSync(() =>
          assert.deepEqual(actual, expected.inventory, 'Staged MLX tree differs from receipt')
        )
        yield* hostNative(() => rename(staged, join(options.sidecars, 'mlx'))).pipe(
          Effect.uninterruptible
        )
      })
    )
  })
}
