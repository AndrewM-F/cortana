/**
 * Stage the inputs electrobun.config.ts copies into the app bundle:
 *   build/client    <- apps/web/dist (run `bun run --cwd ../web build` first)
 *   build/sidecars  <- cortana-desktop-bridge, built with cargo from its own
 *                      workspace (apps/desktop/core), and the `cortana`
 *                      runtime it runs, built from the repository root; both
 *                      land at Resources/app/sidecars, where
 *                      packagedSidecarPath finds them
 *   build/cortana-connectors <- the connector workspace (pyproject.toml and
 *                      src/cortana), written by
 *                      scripts/prepare-desktop-resources.mjs; the bridge's
 *                      installer builds the connector environment from it
 *   build/update-helper.js <- the framework's post-exit update helper, which
 *                      the updater runs to swap in a staged update
 *
 * Usage: bun scripts/stage.ts [--release]
 */
import { chmodSync, copyFileSync, cpSync, existsSync, mkdirSync, rmSync } from 'node:fs'
import { basename, dirname, join, resolve } from 'node:path'
import { sidecarFileName } from '@adea-ai/app-framework/app-bundle'
import { BRIDGE_NAME, CLI_NAME } from '../src/bun/bridge'

const extra = process.argv.slice(2).filter((argument) => argument !== '--release')
if (extra.length) throw new Error(`Unknown arguments: ${extra.join(' ')}`)
const release = process.argv.includes('--release')
const packageRoot = resolve(import.meta.dir, '..')
const repositoryRoot = resolve(packageRoot, '../..')
const webDist = join(repositoryRoot, 'apps/web/dist')
const profile = release ? 'release' : 'debug'

if (!existsSync(join(webDist, 'index.html')))
  throw new Error('apps/web/dist is missing; run `bun run --cwd ../web build` first')

async function run(cmd: string[], failure: string) {
  const child = Bun.spawn({ cmd, stdout: 'inherit', stderr: 'inherit' })
  if ((await child.exited) !== 0) throw new Error(failure)
}

/** cargo-build one binary and return where it landed. */
async function build(manifest: string, crate: string, name: string): Promise<string> {
  await run(
    [
      'cargo',
      'build',
      '--locked',
      '--manifest-path',
      manifest,
      '-p',
      crate,
      '--bin',
      name,
      ...(release ? ['--release'] : []),
    ],
    `${name} build failed`
  )
  return join(dirname(manifest), 'target', profile, sidecarFileName(name, process.platform))
}

// The two workspaces keep separate target directories, so their builds (and
// the connector workspace preparation) run concurrently.
const [binaries] = await Promise.all([
  Promise.all([
    build(
      join(repositoryRoot, 'apps/desktop/core/Cargo.toml'),
      'cortana-desktop-core',
      BRIDGE_NAME
    ),
    build(join(repositoryRoot, 'Cargo.toml'), 'cortana', CLI_NAME),
  ]),
  run(
    ['node', join(repositoryRoot, 'scripts/prepare-desktop-resources.mjs')],
    'connector workspace preparation failed'
  ),
])
const connectorDirectory = join(packageRoot, 'build/cortana-connectors')
const clientDirectory = join(packageRoot, 'build/client')
const sidecarDirectory = join(packageRoot, 'build/sidecars')
const updateHelper = join(packageRoot, 'build/update-helper.js')
rmSync(clientDirectory, { recursive: true, force: true })
rmSync(sidecarDirectory, { recursive: true, force: true })
cpSync(webDist, clientDirectory, { recursive: true })
copyFileSync(Bun.resolveSync('@adea-ai/app-framework/update-helper.js', packageRoot), updateHelper)
mkdirSync(sidecarDirectory, { recursive: true })
for (const built of binaries) {
  const staged = join(sidecarDirectory, basename(built))
  copyFileSync(built, staged)
  chmodSync(staged, 0o755)
}
console.log(
  `Staged ${clientDirectory}, ${sidecarDirectory}, ${connectorDirectory} and ${updateHelper}`
)
