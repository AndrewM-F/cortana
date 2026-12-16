import { access, readFile, readdir } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { resolve } from 'node:path'
import { Effect } from 'effect'
import { hostNative, runHostCli, runHostOperation } from './operation-effect.mjs'

/** @param {string} root @param {string[]} removedFiles */
function snapshotEffect(root, removedFiles) {
  return Effect.gen(function* () {
    /** @type {Set<string>} */
    const present = new Set()
    /** @type {Map<string, string | Error>} */
    const contents = new Map()
    /** @type {Map<string, import('node:fs').Dirent[] | Error>} */
    const directories = new Map()
    /** @param {string} path */
    const check = (path) =>
      hostNative(async () => {
        try {
          await access(path)
          present.add(path)
          return true
        } catch {
          return false
        }
      })
    /** @param {string} path */
    const load = (path) =>
      hostNative(async () => {
        try {
          contents.set(path, await readFile(path, 'utf8'))
        } catch (error) {
          contents.set(path, /** @type {Error} */ (error))
        }
      })
    /** @param {string} path @param {boolean} recursive @returns {Effect.Effect<void, import('./operation-effect.mjs').HostOperationFailure>} */
    const walk = (path, recursive) =>
      Effect.gen(function* () {
        if (!(yield* check(path))) return
        const entries = yield* hostNative(async () => {
          try {
            return await readdir(path, { withFileTypes: true })
          } catch (error) {
            return /** @type {Error} */ (error)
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
      /** @param {string} path */
      existsSync: (path) => present.has(String(path)),
      /** @param {string} path */
      readFileSync: (path) => {
        const value = contents.get(String(path))
        if (value instanceof Error) throw value
        if (value === undefined) throw new Error(`File was not captured: ${String(path)}`)
        return value
      },
      /** @param {string} path */
      readdirSync: (path) => {
        const value = directories.get(String(path))
        if (value instanceof Error) throw value
        if (!value) throw new Error(`Directory was not captured: ${String(path)}`)
        return value
      },
    }
  })
}

/** @param {string} root @param {(root: string, snapshot: any) => string[]} check @param {string[]} removedFiles */
function webUiContractEffect(root, check, removedFiles) {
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

/** @param {string} root @param {(root: string, snapshot: any) => string[]} check @param {string[]} [removedFiles] */
export function runWebUiContract(root, check, removedFiles = []) {
  return runHostCli((signal) =>
    runHostOperation(webUiContractEffect(root, check, removedFiles), { signal })
  )
}
