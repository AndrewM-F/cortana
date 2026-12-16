import {
  assertPosixLaunchLeaseTarget,
  parseDesktopBuildEnvironment,
  runElectrobunBuild,
  tarEnv,
  type BuildEnv,
  type BuildCommandRunner,
  type DesktopBuildEnvironment,
} from '@adea-ai/app-framework/desktop-build'
import { hostedIntelVoiceInputs, hostedIntelVoiceInputsAsync } from './hosted-intel-voice'
import { verifyArchivedVoiceHelpers } from '@adea-ai/app-framework/voice-build'
import { buildPatchedWindowsInstaller } from '@adea-ai/app-framework/windows-extractor-build'
import { join } from 'node:path'
import { verifyVoiceArchive as runVoiceArchiveGate } from '../../../tools/host/voice-archive.mjs'
import { appConfig } from '../src/app-config'
import {
  runDesktopBuildCli,
  runDesktopBuildCommand,
} from '../../../tools/host/desktop-build-command.mjs'

export async function buildDesktop(
  options: {
    environment: DesktopBuildEnvironment
    appName: string
    appRoot: string
    platform?: string
    arch?: string
    env?: BuildEnv
    run?: BuildCommandRunner
  },
  builders: Partial<{
    runElectrobunBuild: typeof runElectrobunBuild
    buildPatchedWindowsInstaller: typeof buildPatchedWindowsInstaller
  }> = {}
) {
  const { environment, appName, appRoot } = options
  const platform = options.platform ?? process.platform
  const arch = options.arch ?? process.arch
  const env = options.env ?? process.env
  assertPosixLaunchLeaseTarget(env, environment, platform, arch)
  if (platform === 'win32' && environment === 'stable') {
    return (builders.buildPatchedWindowsInstaller ?? buildPatchedWindowsInstaller)({
      appRoot,
      appName,
      platform,
      arch,
      env: tarEnv(env, platform),
      uninstall: appConfig.uninstall,
    })
  }
  return (builders.runElectrobunBuild ?? runElectrobunBuild)({
    environment,
    appName,
    cwd: appRoot,
    platform,
    arch,
    env,
    ...(options.run ? { run: options.run } : {}),
  })
}

/**
 * The release gate for the Voice helpers: a stable macOS build must package exactly the helpers
 * voice-helpers.lock.json pins (present, the pinned release and code, never a local staging, no
 * symlinks, and each one starts) at `Resources/app/voice-helpers` of the built app.
 *
 * It reads the app archive (`artifacts/stable-macos-<arch>-<App>.app.tar.zst`): the stable
 * `build/` app is only Electrobun's self-extracting wrapper. The build signs the helpers again,
 * so the framework's gate compares their signature-independent code digest, not the file sha256.
 * Returns the checked archive, or undefined where no helpers ship.
 */
export function verifyPackagedVoiceHelpers(
  options: {
    environment: DesktopBuildEnvironment
    appName: string
    appRoot: string
    platform?: string
    arch?: string
  },
  verify: typeof verifyArchivedVoiceHelpers = verifyArchivedVoiceHelpers
): string | undefined {
  const platform = options.platform ?? process.platform
  const arch = options.arch ?? process.arch
  if (options.environment !== 'stable' || platform !== 'darwin') return undefined
  const archive = join(
    options.appRoot,
    'artifacts',
    `stable-macos-${arch}-${options.appName}.app.tar.zst`
  )
  const intel = hostedIntelVoiceInputs({
    release: true,
    host: { platform, arch },
  })
  return verifyVoiceArchive(options, verify, archive, arch, intel)
}

function verifyVoiceArchive(
  options: { appName: string; appRoot: string },
  verify: typeof verifyArchivedVoiceHelpers,
  archive: string,
  arch: string,
  intel: { appRoot: string } | undefined
) {
  verify({
    appRoot: intel?.appRoot ?? options.appRoot,
    archive,
    appName: options.appName,
    target: arch === 'arm64' ? 'macos-arm64' : 'macos-x64',
  })
  return archive
}

async function verifyPackagedVoiceHelpersAsync(options: {
  environment: DesktopBuildEnvironment
  appName: string
  appRoot: string
  platform?: string
  arch?: string
  signal?: AbortSignal
}) {
  const platform = options.platform ?? process.platform
  const arch = options.arch ?? process.arch
  if (options.environment !== 'stable' || platform !== 'darwin') return undefined
  const archive = join(
    options.appRoot,
    'artifacts',
    `stable-macos-${arch}-${options.appName}.app.tar.zst`
  )
  const intel = await hostedIntelVoiceInputsAsync({
    release: true,
    host: { platform, arch },
    signal: options.signal,
  })
  options.signal?.throwIfAborted()
  await runVoiceArchiveGate({
    script: join(import.meta.dir, 'verify-voice-archive.ts'),
    cwd: options.appRoot,
    appRoot: intel?.appRoot ?? options.appRoot,
    archive,
    appName: options.appName,
    target: arch === 'arm64' ? 'macos-arm64' : 'macos-x64',
    signal: options.signal,
  })
  return archive
}

// stage.ts supplies the update helper and the bundle inputs electrobun.config.ts copies.
if (import.meta.main) {
  const options = {
    environment: parseDesktopBuildEnvironment(process.argv.slice(2)),
    appName: appConfig.name,
    appRoot: process.cwd(),
  }
  await runDesktopBuildCli(async (signal) => {
    await buildDesktop({
      ...options,
      run: (command, commandOptions) => runDesktopBuildCommand(command, commandOptions, signal),
    })
    signal.throwIfAborted()
    await verifyPackagedVoiceHelpersAsync({ ...options, signal })
  })
}
