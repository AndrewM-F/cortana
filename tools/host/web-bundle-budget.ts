import { readHostBytes, readHostText } from './operation-effect.ts'
import { createHash } from 'node:crypto'
import { stat } from 'node:fs/promises'
import { resolve } from 'node:path'
import { Effect } from 'effect'
import { hostNative, hostSync, runHostOperation } from './operation-effect.ts'

type ManifestEntry = { file?: string; css?: string[]; imports?: string[]; isEntry?: boolean }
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
    const entryKey = Object.entries(manifest).find(([, entry]) => entry.isEntry)?.[0]
    const appKey = Object.keys(manifest).find(
      (key) => key.startsWith('_App-') || key.endsWith('/App.tsx') || key === 'src/App.tsx'
    )
    if (!entryKey)
      return yield* hostSync(() => {
        throw new Error('Vite manifest is missing the application entry')
      })
    const initialKeys = options.staticImportKeys(manifest, appKey ? [entryKey, appKey] : [entryKey])
    const productionKeys = new Set(
      Object.keys(manifest).filter(
        (key) => key !== 'src/demo/demoDesktop.ts' && manifest[key]?.file?.endsWith('.js')
      )
    )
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
      options.check(initialBytes, productionBytes, cssBytes + Math.max(...themeSizes))
    )
  })
  return runHostOperation(program, { signal: options.signal })
}
