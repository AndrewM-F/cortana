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
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { stageVoice } from '../../../tools/host/stage-voice.mjs'
import { BRIDGE_NAME, CLI_NAME } from '../src/bun/bridge'
import { recentChangelog } from '../src/bun/changelog'
import { builtExecutable } from './cargo-executable'
import { nativeArchivePin } from './stage-native-runtime'
import { runDesktopStageCli } from '../../../tools/host/stage-desktop.mjs'
import { shouldImportMlxRelease } from '../../../scripts/release/mlx-handoff.mjs'

const extra = process.argv.slice(2).filter((argument) => argument !== '--release')
if (extra.length) throw new Error(`Unknown arguments: ${extra.join(' ')}`)
const release = process.argv.includes('--release')
const importStagedMlx = shouldImportMlxRelease({ release })
const packageRoot = resolve(import.meta.dir, '..')
const repositoryRoot = resolve(packageRoot, '../..')
await runDesktopStageCli({
  repositoryRoot,
  packageRoot,
  release,
  importStagedMlx,
  mlxWorkspace: process.env.CORTANA_MLX_STAGE_WORKSPACE ?? '',
  bridgeName: BRIDGE_NAME,
  cliName: CLI_NAME,
  pin: () => nativeArchivePin(process.platform, process.arch),
  builtExecutable,
  recentChangelog,
  updateHelperSource: fileURLToPath(import.meta.resolve('@adea-ai/app-framework/update-helper.js')),
  stageVoice: ({ intel, mode }, signal) =>
    stageVoice({
      script: join(import.meta.dir, 'stage-voice-child.ts'),
      appRoot: intel?.appRoot ?? packageRoot,
      outDir: join(packageRoot, 'build/voice-helpers'),
      mode,
      cacheDir: intel?.cacheDir ?? join(packageRoot, '.cache/voice-helpers'),
      signal,
    }),
})
