/**
 * Stage the inputs electrobun.config.ts copies into the app bundle:
 *   build/client    <- apps/web/dist (run `bun run --cwd ../web build` first)
 *   build/sidecars  <- cortana-desktop-bridge, built with cargo from its own
 *                      workspace (apps/desktop/core), and the `cortana`
 *                      runtime it runs, built from the repository root; both
 *                      land at Resources/app/sidecars, where
 *                      packagedSidecarPath finds them
 *   build/sidecars/mlx <- Apple Silicon release helper and its Metal resources
 *   build/native-runtimes <- the verified archive for the target's native runtime
 *   build/cortana-connectors <- the connector workspace (pyproject.toml and
 *                      src/cortana), written by
 *                      scripts/desktop/prepare-desktop-resources.mjs; the bridge's
 *                      installer builds the connector environment from it
 *   build/update-helper.js <- the framework's post-exit update helper, which
 *                      the updater runs to swap in a staged update
 *   build/CHANGELOG.md <- the newest release notes from CHANGELOG.md, which the
 *                      updater shows; read at startup, not bundled into the host
 *   build/voice-helpers <- the Voice helpers voice-helpers.lock.json pins
 *                      (dictation and read aloud). A release stages them or fails;
 *                      a development build that cannot (no lock yet, offline)
 *                      records why, and the shell reports voice as unavailable
 *
 * Usage: bun scripts/stage.ts [--release]
 */
import { hostedIntelVoiceInputs } from './hosted-intel-voice'
import {
  chmodSync,
  copyFileSync,
  cpSync,
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { basename, join, resolve } from 'node:path'
import { stageUpdateHelper } from '@adea-ai/app-framework/desktop-build'
import { stageAppVoiceHelpers } from '@adea-ai/app-framework/voice-build'
import { BRIDGE_NAME, CLI_NAME } from '../src/bun/bridge'
import { recentChangelog } from '../src/bun/changelog'
import { builtExecutable } from './cargo-executable'
import { stageNativeRuntime } from './stage-native-runtime'
import {
  importMlxWorkspace,
  shouldImportMlxRelease,
} from '../../../scripts/release/mlx-handoff.mjs'

const extra = process.argv.slice(2).filter((argument) => argument !== '--release')
if (extra.length) throw new Error(`Unknown arguments: ${extra.join(' ')}`)
const release = process.argv.includes('--release')
const importStagedMlx = shouldImportMlxRelease({ release })
const packageRoot = resolve(import.meta.dir, '..')
const repositoryRoot = resolve(packageRoot, '../..')
const webDist = join(repositoryRoot, 'apps/web/dist')

if (!existsSync(join(webDist, 'index.html')))
  throw new Error('apps/web/dist is missing; run `bun run --cwd ../web build` first')

/**
 * Stages the pinned Voice helpers into build/voice-helpers, which electrobun.config.ts copies.
 * The directory always exists afterwards (empty where no helper is published for this platform).
 */
async function stageVoice() {
  const intel = hostedIntelVoiceInputs({ release })
  const outDir = join(packageRoot, 'build/voice-helpers')
  const result = await stageAppVoiceHelpers({
    appRoot: intel?.appRoot ?? packageRoot,
    outDir,
    mode: release ? 'release' : 'development',
    cacheDir: intel?.cacheDir ?? join(packageRoot, '.cache/voice-helpers'),
    env: process.env,
    log: (line) => console.log(line),
  })
  mkdirSync(outDir, { recursive: true })
  return result
}

async function run(cmd: string[], failure: string) {
  const child = Bun.spawn({ cmd, stdout: 'inherit', stderr: 'inherit' })
  if ((await child.exited) !== 0) throw new Error(failure)
}

/** cargo-build one binary and return where it landed. */
async function build(manifest: string, crate: string, name: string): Promise<string> {
  const child = Bun.spawn({
    cmd: [
      'cargo',
      'build',
      '--locked',
      '--message-format=json-render-diagnostics',
      '--manifest-path',
      manifest,
      '-p',
      crate,
      '--bin',
      name,
      ...(release ? ['--release'] : []),
    ],
    stdout: 'pipe',
    stderr: 'inherit',
  })
  const [messages, status] = await Promise.all([new Response(child.stdout).text(), child.exited])
  if (status !== 0) throw new Error(`${name} build failed`)
  return builtExecutable(messages, name)
}

// The two workspaces keep separate target directories by default, so their
// builds (and the connector workspace preparation) run concurrently.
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
    [
      'node',
      join(repositoryRoot, 'scripts/desktop/prepare-desktop-resources.mjs'),
      '--with-python-bootstrap',
    ],
    'connector workspace preparation failed'
  ),
  stageNativeRuntime(join(packageRoot, 'build/native-runtimes')),
])
const connectorDirectory = join(packageRoot, 'build/cortana-connectors')
const clientDirectory = join(packageRoot, 'build/client')
const sidecarDirectory = join(packageRoot, 'build/sidecars')
rmSync(clientDirectory, { recursive: true, force: true })
rmSync(sidecarDirectory, { recursive: true, force: true })
cpSync(webDist, clientDirectory, { recursive: true })
const updateHelper = stageUpdateHelper(join(packageRoot, 'build'))
writeFileSync(
  join(packageRoot, 'build/CHANGELOG.md'),
  recentChangelog(readFileSync(join(repositoryRoot, 'CHANGELOG.md'), 'utf8'))
)
mkdirSync(sidecarDirectory, { recursive: true })
for (const built of binaries) {
  const staged = join(sidecarDirectory, basename(built))
  copyFileSync(built, staged)
  chmodSync(staged, 0o755)
}
if (importStagedMlx) {
  importMlxWorkspace({
    root: repositoryRoot,
    workspace: process.env.CORTANA_MLX_STAGE_WORKSPACE!,
    sidecars: sidecarDirectory,
  })
} else {
  await run(
    [
      'node',
      join(repositoryRoot, 'scripts/release/stage-mlx-runtime.mjs'),
      'build',
      repositoryRoot,
      sidecarDirectory,
    ],
    'MLX runtime preparation failed'
  )
}
const voiceHelpers = await stageVoice()
console.log(
  `Voice helpers: ${voiceHelpers.status}${'reason' in voiceHelpers ? ` (${voiceHelpers.reason})` : ''}`
)
console.log(
  `Staged ${clientDirectory}, ${sidecarDirectory}, ${connectorDirectory} and ${updateHelper}`
)
