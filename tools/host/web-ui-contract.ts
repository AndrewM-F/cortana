import { access, readFile, readdir } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { resolve } from 'node:path'
import { Effect } from 'effect'
import { hostNative, runHostCli, runHostOperation } from './operation-effect.ts'
import type { HostOperationFailure } from './operation-effect.ts'
import type { Dirent } from 'node:fs'

function snapshotEffect(root: string, removedFiles: string[]) {
  return Effect.gen(function* () {
    const present: Set<string> = new Set()
    const contents: Map<string, string | Error> = new Map()
    const directories: Map<string, Dirent[] | Error> = new Map()
    const check = (path: string) =>
      hostNative(async () => {
        try {
          await access(path)
          present.add(path)
          return true
        } catch {
          return false
        }
      })
    const load = (path: string) =>
      hostNative(async () => {
        try {
          contents.set(path, await readFile(path, 'utf8'))
        } catch (error) {
          contents.set(path, error as Error)
        }
      })
    const walk = (path: string, recursive: boolean): Effect.Effect<void, HostOperationFailure> =>
      Effect.gen(function* () {
        if (!(yield* check(path))) return
        const entries = yield* hostNative(async () => {
          try {
            return await readdir(path, { withFileTypes: true })
          } catch (error) {
            return error as Error
          }
        })
        directories.set(path, entries)
        if (entries instanceof Error) return
        yield* Effect.forEach(
          entries,
          (entry) =>
            Effect.gen(function* () {
              const child = resolve(path, entry.name)
              if (!(yield* check(child))) return
              if (recursive && entry.isDirectory()) yield* walk(child, true)
              else if (
                !entry.isDirectory() &&
                (recursive
                  ? /\.(?:css|jsx?|tsx?)$/.test(entry.name)
                  : /^(?:package\.json|vite\.config\.ts|tsconfig(?:\.[\w-]+)?\.json|\.oxlintrc\.json)$/.test(
                      entry.name
                    ))
              )
                yield* load(child)
            }),
          { concurrency: 16, discard: true }
        )
      })
    const paths = [
      'package.json',
      '.oxlintrc.json',
      '.eslintignore',
      'apps/.oxlintrc.json',
      'node_modules/@adea-ai/ui/src/styles/theme.css',
    ]
    yield* Effect.forEach(
      paths,
      (path) =>
        Effect.gen(function* () {
          const file = resolve(root, path)
          if (yield* check(file)) yield* load(file)
        }),
      { concurrency: 8, discard: true }
    )
    yield* check(resolve(root, 'packages/ui'))
    yield* check(resolve(root, 'apps/web/src/components/ui'))
    yield* Effect.forEach(removedFiles, (file) => check(resolve(root, 'apps/web/src', file)), {
      concurrency: 16,
      discard: true,
    })
    yield* walk(resolve(root, 'apps/web'), false)
    yield* walk(resolve(root, 'apps/web/src'), true)
    yield* walk(resolve(root, 'node_modules/@adea-ai/ui/src/components'), true)
    // Node owns package resolution; its resolved source is read through the snapshot.
    const plugin = yield* hostNative(async () => {
      try {
        return createRequire(resolve(root, 'package.json')).resolve('@adea-ai/ui/lint')
      } catch {
        return undefined
      }
    })
    if (plugin) {
      yield* check(plugin)
      yield* load(plugin)
    }
    return {
      existsSync: (path: string) => present.has(String(path)),
      readFileSync: (path: string) => {
        const value = contents.get(String(path))
        if (value instanceof Error) throw value
        if (value === undefined) throw new Error(`File was not captured: ${String(path)}`)
        return value
      },
      readdirSync: (path: string) => {
        const value = directories.get(String(path))
        if (value instanceof Error) throw value
        if (!value) throw new Error(`Directory was not captured: ${String(path)}`)
        return value
      },
    }
  })
}

type WebUiSnapshot = Effect.Success<ReturnType<typeof snapshotEffect>>

function webUiContractEffect(
  root: string,
  check: (root: string, snapshot: WebUiSnapshot) => string[],
  removedFiles: string[]
) {
  return Effect.gen(function* () {
    const snapshot = yield* snapshotEffect(root, removedFiles)
    const failures = yield* Effect.sync(() => check(root, snapshot))
    if (failures.length)
      throw new Error(
        `Web UI contract failed (${failures.length}):\n${failures.map((failure) => `- ${failure}`).join('\n')}`
      )
    yield* Effect.sync(() =>
      console.log(
        'Web UI contract: shared primitives, theme-owned styles, no consumer JSX styles, and strict UI lint rules'
      )
    )
  })
}

export function runWebUiContract(
  root: string,
  check: (root: string, snapshot: WebUiSnapshot) => string[],
  removedFiles: string[] = []
) {
  return runHostCli((signal) =>
    runHostOperation(webUiContractEffect(root, check, removedFiles), { signal })
  )
}
