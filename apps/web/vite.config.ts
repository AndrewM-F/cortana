import { realpathSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname } from 'node:path'

import { defineConfig, searchForWorkspaceRoot, type Plugin } from 'vite'
import solid from 'vite-plugin-solid'
import tailwindcss from '@tailwindcss/vite'
import { tailwindSources } from '@adea-ai/ui/vite'
import { fileURLToPath, URL } from 'node:url'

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

const THEME_BOOT_FILE = 'theme-boot.js'
const webRoot = fileURLToPath(new URL('.', import.meta.url))

export interface CortanaViteConfigOptions {
  /** Override only the source plugin's filesystem root for isolated tooling tests. */
  tailwindSourcesWebRoot?: string
  /** Keep source discovery scoped to the real monorepo when testing from a fixture root. */
  tailwindSourcesRepositoryRoot?: string
}

function themeBoot(): Plugin {
  return {
    name: 'cortana-theme-boot',
    configureServer(server) {
      server.middlewares.use(`/${THEME_BOOT_FILE}`, (_request, response) => {
        response.setHeader('Content-Type', 'text/javascript')
        response.end(themeBootSource())
      })
    },
    generateBundle() {
      this.emitFile({ type: 'asset', fileName: THEME_BOOT_FILE, source: themeBootSource() })
    },
    transformIndexHtml: () => [
      { tag: 'script', attrs: { src: `/${THEME_BOOT_FILE}` }, injectTo: 'head-prepend' },
    ],
  }
}

export function createCortanaViteConfig(options: CortanaViteConfigOptions = {}) {
  return defineConfig({
    plugins: [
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
      solid(),
      tailwindcss(),
    ],
    resolve: {
      alias: {
        '@': fileURLToPath(new URL('./src', import.meta.url)),
      },
    },
    server: {
      host: '127.0.0.1',
      port: 4173,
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
      sourcemap: true,
      manifest: true,
    },
  })
}

export default createCortanaViteConfig()
