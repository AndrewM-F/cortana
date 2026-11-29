import { createHash } from 'node:crypto'
import { existsSync, readFileSync, realpathSync } from 'node:fs'
import { readFile, writeFile } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { dirname, join, resolve } from 'node:path'

import { defineConfig, searchForWorkspaceRoot, type Plugin } from 'vite'
import { lazyPlugins } from 'vite-plus'
import solid from '@solidjs/vite-plugin'
import tailwindcss from '@tailwindcss/vite'
import { tailwindSources } from '@adea-ai/ui/vite'
import { THEME_INDEX } from '@adea-ai/ui/lib/theme-defaults'
import {
  CLIENT_ASSET_ASSET_PATTERN,
  CLIENT_ASSET_CHUNK_PATTERN,
  CLIENT_ASSET_MANIFEST_FILE,
  clientAssetAssetEvidenceKey,
  clientAssetChunkEvidenceKey,
  createClientAssetManifest,
} from '@adea-ai/app-framework/client-asset-manifest'
import { fileURLToPath, URL } from 'node:url'
import { minify } from 'terser'

import { themeBootSource } from './src/themeBoot.ts'

// The shared library owns font choices. Bun resolves its assets outside the
// checkout, so development serves only those dependency directories.
const sharedRequire = createRequire(import.meta.resolve('@adea-ai/ui/package.json'))
const fontPackagePaths = [
  '@fontsource-variable/space-grotesk',
  '@fontsource-variable/jetbrains-mono',
  '@fontsource-variable/geist',
  '@fontsource-variable/geist-mono',
].map((name) => realpathSync(dirname(sharedRequire.resolve(`${name}/package.json`))))

// @solidjs/vite-plugin resolves the `solid` export condition, which points @lucide/solid at its
// JSX barrel: the compiler then compiled the barrel and every icon it pulls in on each build. Its
// published ESM build is the same components already compiled for the DOM (@solidjs/web).
const lucideSolidModule = fileURLToPath(import.meta.resolve('@lucide/solid'))

const LUCIDE_ICON_RENDERER = 'virtual:cortana-lucide-renderer'
const LUCIDE_ICON_MODULE = /[\\/]@lucide[\\/]solid[\\/]dist[\\/]esm[\\/]icons[\\/][^\\/]+\.mjs$/

/**
 * Each @lucide/solid icon module ships React-style `key` props (Solid renders them as stray `key`
 * attributes) and the default `size: 24`, which the icon builder already falls back to. Dropping
 * them trims every icon without changing what renders. The pinned ESM renderer is also
 * identical across the icons, so share its factory instead of repeating it per glyph.
 */
function lucideIconData(): Plugin {
  return {
    name: 'cortana-lucide-icon-data',
    apply: 'build',
    enforce: 'pre',
    resolveId(id) {
      if (id === LUCIDE_ICON_RENDERER) return '\0' + id
    },
    load(id) {
      if (id !== '\0' + LUCIDE_ICON_RENDERER) return
      const icon = JSON.stringify(join(dirname(lucideSolidModule), 'Icon.mjs'))
      return `
        import { createComponent, mergeProps } from '@solidjs/web';
        import Icon from ${icon};
        export const createIcon = (data) => (props) => createComponent(Icon, mergeProps(props, { icon: data }));
      `
    },
    transform: {
      filter: { id: LUCIDE_ICON_MODULE },
      handler(code) {
        const optimised = code.replace(/,\s*key: '[^']*'/g, '').replace(/^\s*size: 24,\n/m, '')
        const imports =
          "import { createComponent, mergeProps } from '@solidjs/web';\nimport Icon from '../Icon.mjs';"
        const render =
          /props => createComponent\(Icon, mergeProps\(props, \{\s*icon: iconData\s*\}\)\)/
        return {
          code:
            optimised.includes(imports) && render.test(optimised)
              ? optimised
                  .replace(imports, `import { createIcon } from '${LUCIDE_ICON_RENDERER}';`)
                  .replace(render, 'createIcon(iconData)')
              : optimised,
          map: null,
        }
      },
    },
  }
}

const THEME_BOOT_FILE = 'theme-boot.js'
const webRoot = fileURLToPath(new URL('.', import.meta.url))

/**
 * The framework client asset manifest: content digests for the hashed build output, which the
 * desktop host serves as immutable and the packaged updater retains across generations.
 */
function frameworkClientAssets() {
  // Keep evidence local to this resolved build config; concurrent builds never share it.
  const namingEvidence = new Map<string, number>()
  let configuredOutputDirectory: string | undefined
  const recordNamingEvidence = (key: string) => {
    namingEvidence.set(key, (namingEvidence.get(key) ?? 0) + 1)
  }
  const hashedOutput = {
    assetFileNames(asset: { name?: string | null; source: string | Uint8Array }) {
      recordNamingEvidence(clientAssetAssetEvidenceKey(asset))
      return CLIENT_ASSET_ASSET_PATTERN
    },
    chunkFileNames(chunk: {
      name: string
      isEntry: boolean
      facadeModuleId?: string | null
      moduleIds?: readonly string[]
    }) {
      recordNamingEvidence(clientAssetChunkEvidenceKey(chunk))
      return CLIENT_ASSET_CHUNK_PATTERN
    },
    entryFileNames(chunk: {
      name: string
      isEntry: boolean
      facadeModuleId?: string | null
      moduleIds?: readonly string[]
    }) {
      recordNamingEvidence(clientAssetChunkEvidenceKey(chunk))
      return CLIENT_ASSET_CHUNK_PATTERN
    },
  }
  const clientAssetManifest: Plugin = {
    name: 'framework-client-asset-manifest',
    apply: 'build',
    enforce: 'post',
    configResolved(config) {
      const output = config.build.rollupOptions.output
      configuredOutputDirectory = resolve(config.root, config.build.outDir)
      if (
        !output ||
        Array.isArray(output) ||
        output.assetFileNames !== hashedOutput.assetFileNames ||
        output.chunkFileNames !== hashedOutput.chunkFileNames ||
        output.entryFileNames !== hashedOutput.entryFileNames
      )
        throw new Error('Client asset caching requires the configured hashed Vite output names')
      if (config.publicDir && existsSync(join(config.publicDir, CLIENT_ASSET_MANIFEST_FILE)))
        throw new Error('The client asset manifest path is reserved for generated build output')
    },
    buildStart: {
      order: 'pre',
      handler() {
        namingEvidence.clear()
      },
    },
    generateBundle(_output, bundle) {
      if (Object.values(bundle).some((item) => item.fileName === CLIENT_ASSET_MANIFEST_FILE))
        throw new Error('The client asset manifest output path is already in use')
      this.emitFile({
        type: 'asset',
        fileName: CLIENT_ASSET_MANIFEST_FILE,
        source: JSON.stringify({ format: 'adea-client-assets-v1', assets: [] }),
      })
    },
    async writeBundle(output, bundle) {
      const candidate = createClientAssetManifest(
        bundle,
        {
          assetFileNames: CLIENT_ASSET_ASSET_PATTERN,
          chunkFileNames: CLIENT_ASSET_CHUNK_PATTERN,
          entryFileNames: CLIENT_ASSET_CHUNK_PATTERN,
        },
        namingEvidence
      )
      const outputDirectory = output.dir ? resolve(output.dir) : configuredOutputDirectory
      if (!outputDirectory) throw new Error('The client asset output directory is unavailable')
      const assets = await Promise.all(
        candidate.assets.map(async ({ path }) => ({
          path,
          sha256: createHash('sha256')
            .update(await readFile(join(outputDirectory, path.slice(1))))
            .digest('hex'),
        }))
      )
      await writeFile(
        join(outputDirectory, CLIENT_ASSET_MANIFEST_FILE),
        JSON.stringify({ ...candidate, assets })
      )
    },
  }

  return { hashedOutput, clientAssetManifest }
}

export interface CortanaViteConfigOptions {
  /** Override only the source plugin's filesystem root for isolated tooling tests. */
  tailwindSourcesWebRoot?: string
  /** Keep source discovery scoped to the real monorepo when testing from a fixture root. */
  tailwindSourcesRepositoryRoot?: string
}

function readThemeStylesheet(id: string): string {
  const source = readFileSync(
    fileURLToPath(import.meta.resolve(`@adea-ai/ui/themes/${id}.css`)),
    'utf8'
  )
  // Boot executes before Vite’s shared stylesheet link. Pin its one palette
  // rule to the root so later base dark rules cannot take first-paint priority.
  const selector = `\n[data-theme='${id}'] {`
  if (source.split(selector).length !== 2) throw new Error(`Unexpected palette rule for ${id}`)
  return source.replace(selector, `\n:root[data-theme='${id}'] {`)
}

function themeBoot(): Plugin {
  const devPrefix = '/__cortana-themes'
  const darkThemes = THEME_INDEX.filter(([, appearance]) => appearance === 'dark').map(([id]) => id)
  const references = new Map<string, string>()
  let building = false
  return {
    name: 'cortana-theme-boot',
    configResolved(config) {
      building = config.command === 'build'
    },
    configureServer(server) {
      const devSheetPaths = Object.fromEntries(
        darkThemes.map((id) => [id, `${devPrefix}/${id}.css`])
      )
      server.middlewares.use(devPrefix, (request, response, next) => {
        const id = /^\/([a-z0-9-]+)\.css$/.exec(request.url ?? '')?.[1]
        if (request.method !== 'GET' || !id || !Object.hasOwn(devSheetPaths, id)) return next()
        response.setHeader('Content-Type', 'text/css; charset=utf-8')
        response.end(readThemeStylesheet(id))
      })
      server.middlewares.use(`/${THEME_BOOT_FILE}`, (_request, response) => {
        response.setHeader('Content-Type', 'text/javascript')
        response.end(themeBootSource(devSheetPaths))
      })
    },
    buildStart() {
      if (!building) return
      references.clear()
      for (const id of darkThemes)
        references.set(
          id,
          this.emitFile({
            type: 'asset',
            name: `theme-${id}.css`,
            source: readThemeStylesheet(id),
          })
        )
    },
    generateBundle() {
      const sheets = Object.fromEntries(
        [...references].map(([id, ref]) => [id, `/${this.getFileName(ref)}`])
      )
      this.emitFile({ type: 'asset', fileName: THEME_BOOT_FILE, source: themeBootSource(sheets) })
    },
    transformIndexHtml: () => [
      { tag: 'script', attrs: { src: `/${THEME_BOOT_FILE}` }, injectTo: 'head-prepend' },
    ],
  }
}

function compressWebChunks(): Plugin {
  // Compress emitted chunks while retaining the existing JavaScript byte budgets.
  return {
    name: 'cortana-compress-web-chunks',
    apply: 'build',
    async renderChunk(code, chunk) {
      const result = await minify(
        { [chunk.fileName]: code },
        {
          module: true,
          compress: { passes: 2 },
          sourceMap: { asObject: true },
        }
      )
      const map = typeof result.map === 'string' ? result.map : JSON.stringify(result.map)
      return result.code ? { code: result.code, map } : null
    },
  }
}

export function createCortanaViteConfig(options: CortanaViteConfigOptions = {}) {
  const { hashedOutput, clientAssetManifest } = frameworkClientAssets()
  return defineConfig({
    // `vp run` resolves this config only to look for tasks; lazyPlugins skips the plugins
    // then, so the Tailwind source scan (about 2 s) runs for real builds and dev only.
    plugins: lazyPlugins(() => [
      themeBoot(),
      tailwindSources({
        name: 'cortana',
        webRoot: options.tailwindSourcesWebRoot ?? webRoot,
        entrypoints: ['src/main.tsx'],
        styleEntry: 'src/shadcn.css',
        ...(options.tailwindSourcesRepositoryRoot
          ? { repositoryRoot: options.tailwindSourcesRepositoryRoot }
          : {}),
      }),
      lucideIconData(),
      solid(),
      tailwindcss(),
      compressWebChunks(),
      clientAssetManifest,
    ]),
    resolve: {
      alias: [
        { find: '@', replacement: fileURLToPath(new URL('./src', import.meta.url)) },
        { find: /^@lucide\/solid$/, replacement: lucideSolidModule },
      ],
    },
    server: {
      host: '127.0.0.1',
      port: 4173,
      // The developer app (apps/desktop-electrobun/developer-app.json) loads the page through
      // the shell's origin, which proxies plain requests only; HMR connects here directly.
      ...(process.env.ADEA_DEVELOPER_APP === '1'
        ? { hmr: { host: '127.0.0.1', port: 4173, clientPort: 4173 } }
        : {}),
      fs: {
        allow: [searchForWorkspaceRoot(process.cwd()), ...fontPackagePaths],
      },
      proxy: {
        '/v1': 'http://127.0.0.1:7331',
        '/healthz': 'http://127.0.0.1:7331',
      },
    },
    build: {
      outDir: 'dist',
      // Retain symbolication files without repeating their URL at the end of every JS chunk.
      sourcemap: 'hidden',
      manifest: true,
      rollupOptions: { output: hashedOutput },
    },
  })
}

export default createCortanaViteConfig()
