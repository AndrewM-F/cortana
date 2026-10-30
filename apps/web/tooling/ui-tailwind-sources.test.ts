import { describe, expect, test } from 'bun:test'
import { readFileSync, realpathSync, rmSync } from 'node:fs'
import { dirname, join, relative, resolve } from 'node:path'

import solid from 'vite-plugin-solid'
import { resolveConfig } from 'vite'

import {
  collectUiSourceFiles,
  formatUiSourceDirectives,
  frameworkSourceRoots,
} from '@adea-ai/ui/vite'

// The discovery rules themselves are tested in @adea-ai/ui; these cover
// Cortana's own wiring and client graph.
const webRoot = resolve(import.meta.dir, '..')

describe('standalone generation', () => {
  // CI lints before it builds, and the shared UI lint compiles shadcn.css, so
  // the generated import must exist without a Vite build having run.
  test('writes the sources the stylesheet imports from a cold cache', () => {
    const cache = join(webRoot, 'node_modules/.cache')
    rmSync(join(cache, 'cortana-ui-tailwind-sources.css'), { force: true })
    rmSync(join(cache, 'cortana-ui-tailwind-sources.json'), { force: true })

    const run = Bun.spawnSync([
      process.execPath,
      join(import.meta.dir, 'generate-ui-tailwind-sources.ts'),
    ])

    expect(run.exitCode).toBe(0)
    const directives = readFileSync(join(cache, 'cortana-ui-tailwind-sources.css'), 'utf8')
    expect(directives).toContain("@source '../@adea-ai/ui/src/lib/utils.ts';")
    expect(
      JSON.parse(readFileSync(join(cache, 'cortana-ui-tailwind-sources.json'), 'utf8'))
    ).toContain('src/lib/utils.ts')
  }, 30_000)
})

describe("Cortana's own client graph", () => {
  test('reaches lazy surfaces and excludes components the app never imports', async () => {
    const config = await resolveConfig(
      { root: webRoot, configFile: false, logLevel: 'silent', plugins: [solid()] },
      'build'
    )
    const resolver = config.createResolver()
    const resolveId = (specifier: string, importer: string) =>
      resolver(specifier, importer, false, false)
    const entrypoint = resolve(webRoot, 'src/main.tsx')
    const manifest = await resolveId('@adea-ai/ui/package.json', entrypoint)
    if (!manifest) throw new Error('unable to resolve @adea-ai/ui/package.json')
    const uiRoot = realpathSync(dirname(manifest))
    const files = (
      await collectUiSourceFiles({
        entrypoint,
        repositoryRoot: resolve(webRoot, '../..'),
        uiPackageRoot: uiRoot,
        uiSourceRoot: resolve(uiRoot, 'src'),
        sourcePackageRoots: await frameworkSourceRoots(resolveId, entrypoint),
        resolveId,
      })
    ).map((file) => relative(uiRoot, file).replaceAll('\\', '/'))

    for (const reached of [
      // Lazy-loaded composites and primitives (App.tsx, settings sections).
      'src/components/composites/about-dialog/about-dialog.tsx',
      'src/components/composites/update-dialog/update-dialog.tsx',
      'src/components/composites/help-center/help-center.tsx',
      // Overlays the shell and Settings open and close.
      'src/components/ui/dialog/dialog.tsx',
      'src/components/ui/tooltip/tooltip.tsx',
      'src/components/ui/dropdown-menu/dropdown-menu.tsx',
      'src/components/ui/popover/popover.tsx',
      'src/components/composites/settings/index.ts',
      // Shared helpers the components compose with.
      'src/lib/utils.ts',
      'src/lib/variants.ts',
      'src/lib/tooltip-focus-gate.ts',
    ])
      expect(files).toContain(reached)
    for (const unreached of [
      // The Settings model picker was the last runtime import; it now renders a
      // native select, so only test files (outside the graph) still use it.
      'src/components/ui/combobox/combobox.tsx',
      'src/components/ui/combobox/index.ts',
      'src/components/ui/combobox/value-combobox.tsx',
      'src/components/ui/calendar/calendar.tsx',
      'src/components/ui/annotation-surface/annotation-surface.tsx',
      'src/components/composites/catalog-browser/catalog-browser.tsx',
      'src/components/conversation/index.ts',
    ])
      expect(files).not.toContain(unreached)

    // The directives point at the stable link, not a machine-specific store path.
    const directives = formatUiSourceDirectives({
      files: files.map((file) => resolve(uiRoot, file)),
      uiPackageRoot: uiRoot,
      stablePackagePath: resolve(webRoot, 'node_modules/@adea-ai/ui'),
      stylesheetPath: resolve(webRoot, 'node_modules/.cache/cortana-ui-tailwind-sources.css'),
    })
    expect(directives).toContain("@source '../@adea-ai/ui/src/lib/utils.ts';")
    expect(directives).not.toContain(uiRoot)
  }, 30_000)
})
