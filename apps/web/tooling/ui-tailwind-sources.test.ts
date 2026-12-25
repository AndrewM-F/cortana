import { describe, expect, test } from 'bun:test'
import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { basename, dirname, join, relative, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'

import solid from '@solidjs/vite-plugin'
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
    const repositoryRoot = resolve(webRoot, '../..')
    const fixtureRoot = mkdtempSync(join(tmpdir(), 'cortana-tailwind-sources-'))
    const cache = join(fixtureRoot, 'node_modules/.cache')
    const stablePackagePath = join(fixtureRoot, 'node_modules/@adea-ai/ui')
    const generatedStylesheet = join(cache, 'cortana-ui-tailwind-sources.css')
    const generatedManifest = join(cache, 'cortana-ui-tailwind-sources.json')
    const configFile = join(fixtureRoot, 'vite.config.ts')

    try {
      symlinkSync(join(webRoot, 'src'), join(fixtureRoot, 'src'), 'dir')
      mkdirSync(dirname(stablePackagePath), { recursive: true })
      symlinkSync(realpathSync(join(webRoot, 'node_modules/@adea-ai/ui')), stablePackagePath, 'dir')
      mkdirSync(cache, { recursive: true })
      writeFileSync(
        configFile,
        [
          `import { createCortanaViteConfig } from ${JSON.stringify(pathToFileURL(join(webRoot, 'vite.config.ts')).href)}`,
          `export default createCortanaViteConfig({ tailwindSourcesWebRoot: ${JSON.stringify(fixtureRoot)}, tailwindSourcesRepositoryRoot: ${JSON.stringify(repositoryRoot)} })`,
          '',
        ].join('\n')
      )

      const run = Bun.spawnSync(
        [
          process.execPath,
          join(import.meta.dir, 'generate-ui-tailwind-sources.ts'),
          '--config',
          configFile,
        ],
        { cwd: webRoot }
      )

      expect(run.exitCode, Buffer.from(run.stderr).toString()).toBe(0)
      const stylesheet = readFileSync(join(webRoot, 'src/shadcn.css'), 'utf8')
      const productionImport = [...stylesheet.matchAll(/^@import '([^']+)';$/gm)]
        .map((match) => match[1])
        .find((path) => path?.endsWith('cortana-ui-tailwind-sources.css'))
      expect(productionImport).toBe('../node_modules/.cache/cortana-ui-tailwind-sources.css')
      expect(resolve(dirname(join(webRoot, 'src/shadcn.css')), productionImport!)).toBe(
        join(webRoot, 'node_modules/.cache/cortana-ui-tailwind-sources.css')
      )
      expect(resolve(fixtureRoot, 'src', productionImport!)).toBe(generatedStylesheet)

      const directives = readFileSync(generatedStylesheet, 'utf8')
      expect(directives).toContain("@source '../@adea-ai/ui/src/lib/utils.ts';")
      expect(JSON.parse(readFileSync(generatedManifest, 'utf8'))).toContain('src/lib/utils.ts')
      expect(realpathSync(stablePackagePath)).toBe(
        realpathSync(join(webRoot, 'node_modules/@adea-ai/ui'))
      )
      expect(generatedStylesheet).not.toBe(
        join(webRoot, 'node_modules/.cache/cortana-ui-tailwind-sources.css')
      )
    } finally {
      rmSync(fixtureRoot, { recursive: true, force: true })
    }
  }, 30_000)
})

describe('framework views', () => {
  test('scans the framework views Cortana renders', () => {
    const styles = resolve(webRoot, 'src')
    const stylesheet = readFileSync(join(styles, 'shadcn.css'), 'utf8')
    const patterns = stylesheet.matchAll(/^@source '([^']+app-framework[^']+)';$/gm)
    const scanned = Array.from(patterns, ([, pattern]) =>
      Array.from(new Bun.Glob(basename(pattern!)).scanSync(resolve(styles, dirname(pattern!))))
    ).flat()
    for (const view of ['app-shell.tsx', 'app-help.tsx', 'app-settings.tsx', 'voice-settings.tsx'])
      expect(scanned).toContain(view)
  })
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
      // Settings lazy-loads ConnectorsSection, which renders CatalogBrowser.
      'src/components/composites/catalog-browser/catalog-browser.tsx',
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
