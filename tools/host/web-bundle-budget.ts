import { readHostBytes, readHostText } from './operation-effect.ts'
import { createHash } from 'node:crypto'
import { stat } from 'node:fs/promises'
import { resolve } from 'node:path'
import { Effect } from 'effect'
import { hostNative, hostSync, runHostOperation } from './operation-effect.ts'

type ManifestEntry = {
  file: string
  dynamicImports?: string[]
  css?: string[]
  imports?: string[]
  isEntry?: boolean
}
type Manifest = Record<string, ManifestEntry>
type AssetManifest = { assets: { path: string; sha256: string }[] }
type BudgetOptions = {
  dist: string
  themeIds: string[]
  staticImportKeys: (manifest: Manifest, roots: string[]) => Set<string>
  check: (initialBytes: number, productionBytes: number, cssBytes: number) => void
  signal?: AbortSignal
}

export function runWebBundleBudget(options: BudgetOptions) {
  const readText = (path: string) =>
    hostNative((signal) => readHostText(resolve(options.dist, path), signal))
  const assetBytes = (files: Iterable<string>) =>
    Effect.gen(function* () {
      let total = 0
      for (const file of files)
        total += (yield* hostNative(() => stat(resolve(options.dist, file)))).size
      return total
    })
  const program = Effect.gen(function* () {
    const manifestText = yield* readText('.vite/manifest.json')
    const manifest = (yield* hostSync(() => JSON.parse(manifestText))) as Manifest
    const entryKey = Object.entries(manifest).find(([, entry]) => entry?.isEntry)?.[0]
    const appKey = Object.keys(manifest).find(
      (key) => key.startsWith('_App-') || key.endsWith('/App.tsx') || key === 'src/App.tsx'
    )
    if (!entryKey)
      return yield* hostSync(() => {
        throw new Error('Vite manifest is missing the application entry')
      })
    // Vite import lists contain manifest keys. A missing row would silently
    // remove its bytes from the traversal and could hide a budget overrun.
    const productionKeys = yield* hostSync(() => {
      const keys = new Set<string>()
      for (const [key, entry] of Object.entries(manifest)) {
        if (typeof entry?.file !== 'string' || !entry.file)
          throw new Error(`Missing Vite output file for ${key}`)
        if (key !== 'src/demo/demoDesktop.ts' && entry.file.endsWith('.js')) keys.add(key)
        for (const imports of [entry.imports, entry.dynamicImports]) {
          if (imports === undefined) continue
          if (!Array.isArray(imports)) throw new Error(`Invalid Vite imports for ${key}`)
          for (const target of imports) {
            if (typeof target !== 'string' || !Object.hasOwn(manifest, target))
              throw new Error(`Missing Vite import ${target} from ${key}`)
          }
        }
      }
      return keys
    })
    const initialKeys = options.staticImportKeys(manifest, appKey ? [entryKey, appKey] : [entryKey])
    const filesFor = (keys: Set<string>) =>
      new Set(
        [...keys].map((key) => manifest[key]?.file).filter((file) => typeof file === 'string')
      )
    const cssFiles = new Set([...productionKeys].flatMap((key) => manifest[key]?.css ?? []))
    const initialBytes = yield* assetBytes(filesFor(initialKeys))
    const productionBytes = yield* assetBytes(filesFor(productionKeys))
    const cssBytes = yield* assetBytes(cssFiles)
    const assetsText = yield* readText('client-assets-manifest.json')
    const assets = (yield* hostSync(() => JSON.parse(assetsText))) as AssetManifest
    const boot = yield* readText('theme-boot.js')
    const themeSizes = yield* Effect.forEach(options.themeIds, (id) =>
      Effect.gen(function* () {
        const prefix = `/assets/theme-${id}-`
        const matches = assets.assets.filter(
          (asset) =>
            asset.path.startsWith(prefix) &&
            /^[a-zA-Z0-9_-]{8}\.css$/.test(asset.path.slice(prefix.length))
        )
        if (matches.length !== 1 || !boot.includes(JSON.stringify(matches[0].path)))
          return yield* hostSync(() => {
            throw new Error(`Expected one retained boot stylesheet for ${id}`)
          })
        const bytes = yield* hostNative((signal) =>
          readHostBytes(resolve(options.dist, matches[0].path.slice(1)), signal)
        )
        yield* hostSync(() => {
          if (createHash('sha256').update(bytes).digest('hex') !== matches[0].sha256)
            throw new Error(`Boot stylesheet digest changed for ${id}`)
        })
        return bytes.length
      })
    )
    yield* hostSync(() =>
      options.check(initialBytes, productionBytes, cssBytes + Math.max(0, ...themeSizes))
    )
  })
  return runHostOperation(program, { signal: options.signal })
}
