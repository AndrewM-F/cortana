/**
 * Stage the inputs electrobun.config.ts copies into the app bundle:
 *   build/client    <- apps/web/dist (run `bun run --cwd ../web build` first)
 *   build/sidecars  <- cortana-desktop-bridge, built with cargo from the
 *                      desktop workspace (apps/desktop/src-tauri); it lands at
 *                      Resources/app/sidecars, where packagedSidecarPath finds it
 *
 * Usage: bun scripts/stage.ts [--release]
 */
import { chmodSync, copyFileSync, cpSync, existsSync, mkdirSync, rmSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { sidecarFileName } from '@adea-ai/app-framework/app-bundle'
import { BRIDGE_NAME } from '../src/bun/bridge'

const extra = process.argv.slice(2).filter((argument) => argument !== '--release')
if (extra.length) throw new Error(`Unknown arguments: ${extra.join(' ')}`)
const release = process.argv.includes('--release')
const packageRoot = resolve(import.meta.dir, '..')
const repositoryRoot = resolve(packageRoot, '../..')
const webDist = join(repositoryRoot, 'apps/web/dist')
const desktopManifest = join(repositoryRoot, 'apps/desktop/src-tauri/Cargo.toml')
const binary = sidecarFileName(BRIDGE_NAME, process.platform)

if (!existsSync(join(webDist, 'index.html')))
  throw new Error('apps/web/dist is missing; run `bun run --cwd ../web build` first')

const cargo = Bun.spawnSync({
  cmd: [
    'cargo',
    'build',
    '--locked',
    '--manifest-path',
    desktopManifest,
    '-p',
    'cortana-desktop-core',
    '--bin',
    BRIDGE_NAME,
    ...(release ? ['--release'] : []),
  ],
  stdout: 'inherit',
  stderr: 'inherit',
})
if (cargo.exitCode !== 0) throw new Error('cortana-desktop-bridge build failed')

const built = join(
  repositoryRoot,
  'apps/desktop/src-tauri/target',
  release ? 'release' : 'debug',
  binary
)
const clientDirectory = join(packageRoot, 'build/client')
const sidecarDirectory = join(packageRoot, 'build/sidecars')
rmSync(clientDirectory, { recursive: true, force: true })
rmSync(sidecarDirectory, { recursive: true, force: true })
cpSync(webDist, clientDirectory, { recursive: true })
mkdirSync(sidecarDirectory, { recursive: true })
copyFileSync(built, join(sidecarDirectory, binary))
chmodSync(join(sidecarDirectory, binary), 0o755)
console.log(`Staged ${clientDirectory} and ${join(sidecarDirectory, binary)}`)
