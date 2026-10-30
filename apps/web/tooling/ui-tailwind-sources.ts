import {
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  realpathSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs'
import { basename, dirname, extname, isAbsolute, relative, resolve, sep } from 'node:path'
import {
  defaultExport,
  directRuntimeExports,
  runtimeReexports,
  dynamicRuntimeImports,
  hasRuntimeDeclaration,
  parseSource,
  selectNamespace,
  staticRuntimeImports,
} from '../../../scripts/source-parser.mjs'

import { normalizePath, type Plugin, type ResolvedConfig } from 'vite'

type Selection = { kind: 'execute' | 'side-effect' | 'all' } | { kind: 'named'; names: string[] }

interface RuntimeImport {
  specifier: string
  selection: Selection
}

interface ExportTarget {
  file: string
  selection: Selection
}

interface ParsedModule {
  file: string
  syntax: unknown
}

export interface SourceDiscoveryOptions {
  entrypoint: string | string[]
  repositoryRoot: string
  uiPackageRoot: string
  uiSourceRoot: string
  /** Source roots of installed packages (such as the app framework) whose shared views render UI modules. */
  sourcePackageRoots?: string[]
  resolveId(specifier: string, importer: string): Promise<string | undefined>
}

export interface SourceDirectiveOptions {
  files: string[]
  uiPackageRoot: string
  stablePackagePath: string
  stylesheetPath: string
}

function modulePath(id: string): string {
  const withoutQuery = id.split('?')[0] ?? id
  const absolute = resolve(withoutQuery)
  try {
    return realpathSync(absolute)
  } catch {
    return absolute
  }
}

function inside(path: string, root: string): boolean {
  const pathFromRoot = relative(root, path)
  return (
    pathFromRoot === '' ||
    (pathFromRoot !== '..' && !pathFromRoot.startsWith(`..${sep}`) && !isAbsolute(pathFromRoot))
  )
}

function isWorkspaceSourceFile(
  path: string,
  repositoryRoot: string,
  sourcePackageRoots: readonly string[] = []
): boolean {
  if (sourcePackageRoots.some((root) => inside(path, root))) return true
  if (!inside(path, repositoryRoot)) return false
  const segments = relative(repositoryRoot, path).split(sep)
  return (
    (segments[0] === 'apps' || segments[0] === 'packages') &&
    segments.includes('src') &&
    !segments.includes('node_modules')
  )
}

function isCodeFile(path: string): boolean {
  return ['.ts', '.tsx', '.mts', '.cts', '.js', '.jsx', '.mjs', '.cjs'].includes(extname(path))
}

function readModule(path: string, cache: Map<string, ParsedModule>): ParsedModule {
  const file = modulePath(path)
  const cached = cache.get(file)
  if (cached) return cached
  const source = readFileSync(file, 'utf8')
  const parsed: ParsedModule = { file, syntax: parseSource(file, source) }
  cache.set(file, parsed)
  return parsed
}

function runtimeImports(parsed: ParsedModule): RuntimeImport[] {
  const imports: RuntimeImport[] = []

  for (const entry of staticRuntimeImports(parsed.syntax)) {
    if (entry.kind === 'side-effect') {
      imports.push({ specifier: entry.specifier, selection: { kind: 'side-effect' } })
      continue
    }
    const namespace = entry.bindings.find((binding) => binding.imported === '*')
    if (namespace) {
      const selection = selectNamespace(parsed.syntax, namespace.local)
      if (selection) imports.push({ specifier: entry.specifier, selection })
    } else {
      imports.push({
        specifier: entry.specifier,
        selection: {
          kind: 'named',
          names: [...new Set(entry.bindings.map((binding) => binding.imported))].toSorted(),
        },
      })
    }
  }

  imports.push(...dynamicRuntimeImports(parsed.syntax, parsed.file))
  return imports
}

function localRuntimeBinding(
  file: string,
  localName: string,
  cache: Map<string, ParsedModule>
): RuntimeImport | undefined {
  const parsed = readModule(file, cache)
  for (const entry of staticRuntimeImports(parsed.syntax)) {
    const binding = entry.bindings.find((candidate) => candidate.local === localName)
    if (binding)
      return {
        specifier: entry.specifier,
        selection:
          binding.imported === '*' ? { kind: 'all' } : { kind: 'named', names: [binding.imported] },
      }
  }
  return undefined
}

function hasLocalRuntimeBinding(
  file: string,
  localName: string,
  cache: Map<string, ParsedModule>
): boolean {
  return hasRuntimeDeclaration(readModule(file, cache).syntax, localName)
}

function modifierExport(file: string, name: string, cache: Map<string, ParsedModule>): boolean {
  return directRuntimeExports(readModule(file, cache).syntax).includes(name)
}

export async function collectUiSourceFiles(options: SourceDiscoveryOptions): Promise<string[]> {
  const repositoryRoot = realpathSync(options.repositoryRoot)
  const uiSourceRoot = realpathSync(options.uiSourceRoot)
  const sourcePackageRoots = (options.sourcePackageRoots ?? []).map((root) => realpathSync(root))
  const entrypoints = (
    Array.isArray(options.entrypoint) ? options.entrypoint : [options.entrypoint]
  ).map((entrypoint) => realpathSync(entrypoint))
  const cache = new Map<string, ParsedModule>()
  const visited = new Set<string>()
  const files = new Set<string>()
  const publishedUiResolutions: string[] = []

  const resolveImport = async (
    specifier: string,
    importer: string,
    selection: Selection
  ): Promise<void> => {
    const importerIsUi = inside(importer, uiSourceRoot)
    const isPublishedUiImport = specifier === '@adea-ai/ui' || specifier.startsWith('@adea-ai/ui/')
    const resolved = await options.resolveId(specifier, importer)
    if (isPublishedUiImport)
      publishedUiResolutions.push(`${specifier} -> ${resolved ?? '(unresolved)'}`)
    if (!resolved) {
      if (isPublishedUiImport || importerIsUi)
        throw new Error(
          `[cortana-ui-tailwind-sources] unable to resolve runtime import '${specifier}' from ${importer}`
        )
      return
    }

    const target = modulePath(resolved)
    if (!isCodeFile(target)) return
    if (isPublishedUiImport && !inside(target, uiSourceRoot)) {
      throw new Error(
        `[cortana-ui-tailwind-sources] '${specifier}' resolved outside published UI source: ${target}`
      )
    }
    if (
      inside(target, uiSourceRoot) ||
      isWorkspaceSourceFile(target, repositoryRoot, sourcePackageRoots)
    ) {
      await visit(target, selection)
      return
    }
  }

  const resolveExportTargets = async (
    file: string,
    name: string,
    chain: Set<string>
  ): Promise<ExportTarget[]> => {
    const key = `${file}\0${name}`
    if (chain.has(key)) return []
    const nextChain = new Set(chain).add(key)
    const parsed = readModule(file, cache)
    const targets: ExportTarget[] = []

    if (modifierExport(file, name, cache)) targets.push({ file, selection: { kind: 'execute' } })

    for (const entry of runtimeReexports(parsed.syntax)) {
      if (entry.kind === 'empty') continue
      if (entry.kind === 'named' && !entry.source) {
        if (entry.exported !== name) continue
        const imported = await localRuntimeBinding(file, entry.imported, cache)
        if (imported) {
          const resolved = await options.resolveId(imported.specifier, file)
          if (resolved) targets.push({ file: modulePath(resolved), selection: imported.selection })
          else if (inside(file, uiSourceRoot))
            throw new Error(
              `[cortana-ui-tailwind-sources] unable to resolve local re-export '${imported.specifier}' from ${file}`
            )
        } else if (hasLocalRuntimeBinding(file, entry.imported, cache))
          targets.push({ file, selection: { kind: 'execute' } })
        continue
      }
      if (
        !entry.source ||
        (entry.kind !== 'star' && entry.exported !== name) ||
        (entry.kind === 'star' && name === 'default')
      )
        continue
      if (entry.source === 'lucide-solid') {
        targets.push({ file, selection: { kind: 'execute' } })
        continue
      }
      const resolved = await options.resolveId(entry.source, file)
      if (!resolved) {
        if (inside(file, uiSourceRoot) && entry.kind !== 'namespace')
          throw new Error(
            `[cortana-ui-tailwind-sources] unable to resolve re-export '${entry.source}' from ${file}`
          )
        continue
      }
      if (entry.kind === 'star')
        targets.push(...(await resolveExportTargets(modulePath(resolved), name, nextChain)))
      else if (entry.kind === 'namespace')
        targets.push({ file: modulePath(resolved), selection: { kind: 'all' } })
      else
        targets.push({
          file: modulePath(resolved),
          selection: { kind: 'named', names: [entry.imported] },
        })
    }
    if (name === 'default') {
      const entry = defaultExport(parsed.syntax)
      if (entry?.kind === 'identifier') {
        const imported = await localRuntimeBinding(file, entry.name, cache)
        if (imported) {
          const resolved = await options.resolveId(imported.specifier, file)
          if (resolved) targets.push({ file: modulePath(resolved), selection: imported.selection })
        } else targets.push({ file, selection: { kind: 'execute' } })
      } else if (entry) targets.push({ file, selection: { kind: 'execute' } })
    }

    return deduplicateTargets(targets)
  }

  const runtimeExportNames = async (file: string, chain: Set<string>): Promise<string[]> => {
    if (chain.has(file)) return []
    const nextChain = new Set(chain).add(file)
    const parsed = readModule(file, cache)
    const names = new Set(directRuntimeExports(parsed.syntax))
    for (const entry of runtimeReexports(parsed.syntax)) {
      if (!entry.source) {
        if (entry.kind === 'named') names.add(entry.exported)
        continue
      }
      if (entry.kind === 'star' && entry.source === 'lucide-solid') continue
      const resolved = await options.resolveId(entry.source, file)
      if (!resolved) {
        if (inside(file, uiSourceRoot))
          throw new Error(
            `[cortana-ui-tailwind-sources] unable to resolve re-export '${entry.source}' from ${file}`
          )
        continue
      }
      if (entry.kind === 'named' || entry.kind === 'namespace') names.add(entry.exported)
      else if (entry.kind === 'star')
        for (const name of await runtimeExportNames(modulePath(resolved), nextChain))
          if (name !== 'default') names.add(name)
    }
    return [...names].toSorted()
  }

  const visit = async (path: string, selection: Selection): Promise<void> => {
    const file = modulePath(path)
    if (!isCodeFile(file)) return
    if (
      !inside(file, uiSourceRoot) &&
      !isWorkspaceSourceFile(file, repositoryRoot, sourcePackageRoots)
    )
      return
    const key = `${file}\0${selection.kind === 'named' ? selection.names.join(',') : selection.kind}`
    if (visited.has(key)) return
    visited.add(key)
    const parsed = readModule(file, cache)
    const isUiSource = inside(file, uiSourceRoot)
    if (isUiSource) files.add(file)

    const moduleImports = runtimeImports(parsed)
    // Follow all runtime imports of every visited module. Even when a module
    // is reached through a side-effect import, its own imports may execute
    // setup code or register UI components needed by the consumer.
    for (const dependency of moduleImports) {
      await resolveImport(dependency.specifier, file, dependency.selection)
    }

    if (selection.kind === 'execute' || selection.kind === 'side-effect') return
    const names =
      selection.kind === 'named' ? selection.names : await runtimeExportNames(file, new Set())
    for (const name of names) {
      const targets = await resolveExportTargets(file, name, new Set())
      if (!targets.length) {
        throw new Error(
          `[cortana-ui-tailwind-sources] unable to resolve runtime export '${name}' from ${file}`
        )
      }
      for (const target of targets) await visit(target.file, target.selection)
    }
  }

  for (const entrypoint of entrypoints) await visit(entrypoint, { kind: 'execute' })
  if (files.size === 0)
    throw new Error(
      `[cortana-ui-tailwind-sources] the client import graph resolved no shared UI source files from ${entrypoints.join(', ')}; package imports: ${publishedUiResolutions.slice(0, 8).join('; ') || '(none)'}`
    )
  return [...files].toSorted()
}

function deduplicateTargets(targets: ExportTarget[]): ExportTarget[] {
  const unique = new Map<string, ExportTarget>()
  for (const target of targets) {
    const key = `${target.file}\0${target.selection.kind === 'named' ? target.selection.names.join(',') : target.selection.kind}`
    unique.set(key, target)
  }
  return [...unique.values()]
}

function filesBelow(directory: string): string[] {
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const path = resolve(directory, entry.name)
    if (entry.isDirectory()) return filesBelow(path)
    return entry.isFile() ? [path] : []
  })
}

/**
 * Tailwind's scanner widens a file `@source` to that file's whole directory
 * tree, so a reached `button/button.tsx` would also pull in an unused sibling
 * (and a reached package-root barrel would pull in every component). Negate
 * every file in those trees the import graph did not reach to keep discovery
 * exact to the module.
 */
export function formatUiSourceDirectives(options: SourceDirectiveOptions): string {
  const packageRoot = realpathSync(options.uiPackageRoot)
  const stylesheetDirectory = dirname(resolve(options.stylesheetPath))
  const directive = (file: string, negated: boolean) => {
    if (!inside(file, packageRoot))
      throw new Error(`[cortana-ui-tailwind-sources] source is outside published package: ${file}`)
    const stableFile = resolve(options.stablePackagePath, relative(packageRoot, file))
    const relativePath = relative(stylesheetDirectory, stableFile).replaceAll('\\', '/')
    if (isAbsolute(relativePath))
      throw new Error(
        `[cortana-ui-tailwind-sources] generated source path is not portable: ${relativePath}`
      )
    return `@source ${negated ? 'not ' : ''}'${relativePath}';`
  }
  const included = [...new Set(options.files.map((path) => realpathSync(path)))].toSorted()
  const includedSet = new Set(included)
  const scannedTrees = [...new Set(included.map((file) => dirname(file)))]
    .toSorted()
    .filter((directory, index, all) => !all.slice(0, index).some((root) => inside(directory, root)))
  const excluded = scannedTrees
    .flatMap((directory) => filesBelow(directory))
    .filter((file) => !includedSet.has(file))
    .toSorted()
  return `${[
    ...included.map((file) => directive(file, false)),
    ...excluded.map((file) => directive(file, true)),
  ].join('\n')}\n`
}

/**
 * The rendered shared UI source modules (by package-relative path) that the
 * generated directives do not cover. Ids may carry Vite query suffixes.
 */
export function missingRenderedUiSources(
  renderedIds: string[],
  generatedFiles: string[],
  uiRoot: string
): string[] {
  const uiSourceRoot = resolve(uiRoot, 'src')
  const generated = new Set(generatedFiles.map((file) => modulePath(file)))
  return [
    ...new Set(
      renderedIds
        .map((id) => modulePath(id))
        .filter((file) => isCodeFile(file) && inside(file, uiSourceRoot) && !generated.has(file))
        .map((file) => relative(uiRoot, file).replaceAll('\\', '/'))
    ),
  ].toSorted()
}

function writeIfChanged(path: string, content: string) {
  let current: string | undefined
  try {
    current = readFileSync(path, 'utf8')
  } catch {
    // The first invocation creates the ignored generated file.
  }
  if (current === content) return
  mkdirSync(dirname(path), { recursive: true })
  writeFileSync(path, content)
}

/**
 * The framework package's published `src` directory holding `file`: the
 * nearest `src` ancestor whose parent is the @adea-ai/app-framework package.
 * Its views live in subdirectories (`src/views`) and import across `src`.
 */
function frameworkSourceRoot(file: string): string {
  for (
    let directory = dirname(file);
    dirname(directory) !== directory;
    directory = dirname(directory)
  ) {
    if (basename(directory) !== 'src') continue
    try {
      const manifest = JSON.parse(readFileSync(resolve(directory, '../package.json'), 'utf8')) as {
        name?: unknown
      }
      if (manifest.name === '@adea-ai/app-framework') return directory
    } catch {
      // Not the package root; keep walking up.
    }
  }
  return dirname(file)
}

/**
 * The framework's shared views (Help Center and friends) import shared UI
 * modules from its published source, so its graph counts as Cortana's.
 */
export async function frameworkSourceRoots(
  resolveId: (specifier: string, importer: string) => Promise<string | undefined>,
  entrypoint: string
): Promise<string[]> {
  const framework = await resolveId('@adea-ai/app-framework/app-help', entrypoint)
  if (!framework) return []
  const root = frameworkSourceRoot(realpathSync(modulePath(framework)))
  if (basename(root) !== 'src')
    throw new Error(
      `[cortana-ui-tailwind-sources] @adea-ai/app-framework resolved outside its published source: ${root}`
    )
  return [root]
}

export interface UiSourcePaths {
  entrypoint: string
  repositoryRoot: string
  stablePackagePath: string
  stylesheetPath: string
  manifestPath: string
  styleEntry: string
}

// The generated directives live in the ignored Vite cache next to the stable
// package link they reference, so every path in them stays checkout-relative.
export function uiSourcePaths(webRoot: string): UiSourcePaths {
  return {
    entrypoint: resolve(webRoot, 'src/main.tsx'),
    repositoryRoot: resolve(webRoot, '../..'),
    stablePackagePath: resolve(webRoot, 'node_modules/@adea-ai/ui'),
    stylesheetPath: resolve(webRoot, 'node_modules/.cache/cortana-ui-tailwind-sources.css'),
    manifestPath: resolve(webRoot, 'node_modules/.cache/cortana-ui-tailwind-sources.json'),
    styleEntry: resolve(webRoot, 'src/shadcn.css'),
  }
}

type Resolver = (specifier: string, importer: string) => Promise<string | undefined>

function viteResolver(config: ResolvedConfig): Resolver {
  const resolver = config.createResolver()
  return (specifier, importer) => resolver(specifier, importer, false, false)
}

/**
 * Generate Tailwind `@source` directives for exactly the published shared UI
 * modules Cortana's client graph reaches (static, re-exported and literal lazy
 * imports), instead of scanning every component the package ships. The build
 * then fails if Rolldown rendered a shared UI module the directives missed, so
 * a discovery gap can never ship unstyled.
 */
export function selectiveUiSourcePlugin(webRoot: string): Plugin {
  const paths = uiSourcePaths(webRoot)
  let uiRoot = ''
  let uiSourceRoot = ''
  let sourcePackageRoots: string[] = []
  let repositoryRoot = ''
  let generatedFiles: string[] = []

  const generate = async (resolveId: Resolver): Promise<string[]> => {
    const files = await collectUiSourceFiles({
      entrypoint: paths.entrypoint,
      repositoryRoot,
      uiPackageRoot: uiRoot,
      uiSourceRoot,
      sourcePackageRoots,
      resolveId,
    })
    writeIfChanged(
      paths.stylesheetPath,
      formatUiSourceDirectives({
        files,
        uiPackageRoot: uiRoot,
        stablePackagePath: paths.stablePackagePath,
        stylesheetPath: paths.stylesheetPath,
      })
    )
    writeIfChanged(
      paths.manifestPath,
      `${JSON.stringify(packageRelativePaths(files, uiRoot), null, 2)}\n`
    )
    return files
  }

  return {
    name: 'cortana-selective-ui-tailwind-sources',
    enforce: 'pre',
    async configResolved(config) {
      repositoryRoot = realpathSync(paths.repositoryRoot)
      const resolveId = viteResolver(config)
      const manifest = await resolveId('@adea-ai/ui/package.json', paths.entrypoint)
      if (!manifest)
        throw new Error('[cortana-ui-tailwind-sources] unable to resolve @adea-ai/ui/package.json')
      uiRoot = realpathSync(dirname(modulePath(manifest)))
      uiSourceRoot = realpathSync(resolve(uiRoot, 'src'))
      sourcePackageRoots = await frameworkSourceRoots(resolveId, paths.entrypoint)
      // Bun links the package here; a hoisted install may not, while the
      // generated directives reference the package through this stable path.
      if (!existsSync(paths.stablePackagePath)) {
        mkdirSync(dirname(paths.stablePackagePath), { recursive: true })
        symlinkSync(uiRoot, paths.stablePackagePath, 'dir')
      }
      if (realpathSync(paths.stablePackagePath) !== uiRoot)
        throw new Error(
          `[cortana-ui-tailwind-sources] stable package link ${paths.stablePackagePath} does not resolve to ${uiRoot}`
        )
      generatedFiles = await generate(resolveId)
    },
    async handleHotUpdate({ file, modules, server }) {
      if (!generatedFiles.length || !isCodeFile(file)) return
      const previous = packageRelativePaths(generatedFiles, uiRoot).join('\n')
      generatedFiles = await generate(viteResolver(server.config))
      if (packageRelativePaths(generatedFiles, uiRoot).join('\n') === previous) return
      // Keep lexical graph keys; aliased roots may use their physical path instead.
      const styles =
        server.moduleGraph.getModulesByFile(normalizePath(paths.styleEntry)) ??
        server.moduleGraph.getModulesByFile(normalizePath(modulePath(paths.styleEntry)))
      if (!styles) return
      for (const module of styles) server.moduleGraph.invalidateModule(module)
      // Returning only the stylesheet would drop the edited module from the
      // update list, so keep the modules Vite already selected for the file.
      return [...new Set([...modules, ...styles])]
    },
    generateBundle(_options, bundle) {
      const renderedIds: string[] = []
      for (const output of Object.values(bundle)) {
        if (output.type !== 'chunk') continue
        for (const [id, module] of Object.entries(output.modules)) {
          // Rolldown also records wholly tree-shaken modules with zero bytes.
          if (module.renderedLength > 0) renderedIds.push(id)
        }
      }
      if (!renderedIds.some((id) => inside(modulePath(id), uiSourceRoot)))
        this.error('[cortana-ui-tailwind-sources] the bundle rendered no shared UI source modules')
      const missing = missingRenderedUiSources(renderedIds, generatedFiles, uiRoot)
      if (missing.length)
        this.error(
          `[cortana-ui-tailwind-sources] Tailwind source discovery missed rendered shared UI modules:\n${missing.map((path) => `- ${path}`).join('\n')}`
        )
    },
  }
}

function packageRelativePaths(files: string[], uiRoot: string): string[] {
  return files.map((file) => relative(uiRoot, file).replaceAll('\\', '/')).toSorted()
}
