import { createHash } from 'node:crypto'
import { access, realpath, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { Effect } from 'effect'
import { hostNative, readHostBytes, readHostText, runHostOperation } from './operation-effect.mjs'

/** @param {string[]} paths */
export function resolveFontDirectories(paths) {
  return runHostOperation(
    Effect.forEach(paths, (path) => hostNative(() => realpath(path)), { concurrency: 'unbounded' })
  )
}

/** @param {string} path */
export function vitePathExists(path) {
  return runHostOperation(
    hostNative(async () => {
      try {
        await access(path)
        return true
      } catch {
        return false
      }
    })
  )
}

/** @param {string} path @param {string} id */
export function readThemeStylesheet(path, id) {
  return runHostOperation(
    Effect.gen(function* () {
      const source = yield* hostNative((signal) => readHostText(path, signal))
      const selector = `\n[data-theme='${id}'] {`
      if (source.split(selector).length !== 2) throw new Error(`Unexpected palette rule for ${id}`)
      return source.replace(selector, `\n:root[data-theme='${id}'] {`)
    })
  )
}

/** @param {string} outputDirectory @param {string} name @param {{assets: readonly {path: string}[]}} candidate */
export function writeClientAssets(outputDirectory, name, candidate) {
  return runHostOperation(
    Effect.gen(function* () {
      const assets = yield* Effect.forEach(
        candidate.assets,
        ({ path }) =>
          Effect.gen(function* () {
            const bytes = yield* hostNative((signal) =>
              readHostBytes(join(outputDirectory, path.slice(1)), signal)
            )
            return { path, sha256: createHash('sha256').update(bytes).digest('hex') }
          }),
        { concurrency: 'unbounded' }
      )
      yield* hostNative(() =>
        writeFile(join(outputDirectory, name), JSON.stringify({ ...candidate, assets }))
      )
    })
  )
}
