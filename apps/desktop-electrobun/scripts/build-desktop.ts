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
import { buildPatchedWindowsInstaller } from '@adea-ai/app-framework/windows-extractor-build'
import { join } from 'node:path'
import { verifyVoiceArchive as runVoiceArchiveGate } from '../../../tools/host/voice-archive.ts'
import { appConfig } from '../src/app-config'
import { runPackagedVoiceGate, type PackagedVoiceTarget } from './packaged-voice'
import {
  runDesktopBuildCli,
  runDesktopBuildCommand,
} from '../../../tools/host/desktop-build-command.ts'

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
 * The release gate for the Voice helpers: a stable build must package exactly the helpers
 * voice-helpers.lock.json pins (present, the pinned release and code, never a local staging, no
 * symlinks, and each one starts) at `Resources/app/voice-helpers` of the built app.
 *
 * It reads the app archive (`artifacts/stable-<os>-<arch>-<App>[.app].tar.zst`): the stable
 * `build/` app is only Electrobun's self-extracting wrapper. macOS signs the helpers again, so the
 * framework's gate compares their signature-independent code digest, not the file sha256.
 * Returns the checked archive, or undefined for a development build.
 */
export function verifyPackagedVoiceHelpers(
  options: {
    environment: DesktopBuildEnvironment
    appName: string
    appRoot: string
    platform?: string
    arch?: string
  },
  verify: typeof runPackagedVoiceGate = runPackagedVoiceGate
): string | undefined {
  const platform = options.platform ?? process.platform
  const arch = options.arch ?? process.arch
  const packaged = packagedVoice(options, platform, arch)
  if (!packaged) return undefined
  const intel = hostedIntelVoiceInputs({
    release: true,
    host: { platform, arch },
  })
  return verifyVoiceArchive(options, verify, packaged, intel)
}

function verifyVoiceArchive(
  options: { appName: string; appRoot: string },
  verify: typeof runPackagedVoiceGate,
  packaged: { archive: string; target: PackagedVoiceTarget },
  intel: { appRoot: string } | undefined
) {
  verify({
    appRoot: intel?.appRoot ?? options.appRoot,
    appName: options.appName,
    ...packaged,
  })
  return packaged.archive
}

/** The archive a stable build leaves in `artifacts/`, and the platform its helpers are for. */
function packagedVoice(
  options: { environment: DesktopBuildEnvironment; appName: string; appRoot: string },
  platform: string,
  arch: string
): { archive: string; target: PackagedVoiceTarget } | undefined {
  if (options.environment !== 'stable') return undefined
  const cpu = arch === 'arm64' ? 'arm64' : 'x64'
  const [name, target] =
    platform === 'darwin'
      ? [`stable-macos-${arch}-${options.appName}.app.tar.zst`, `macos-${cpu}` as const]
      : platform === 'linux'
        ? [`stable-linux-${arch}-${options.appName}.tar.zst`, `linux-${cpu}` as const]
        : platform === 'win32'
          ? [`stable-win-${arch}-${options.appName}.tar.zst`, 'windows-x64' as const]
          : [undefined, undefined]
  if (!name || !target) return undefined
  return { archive: join(options.appRoot, 'artifacts', name), target }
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
  const packaged = packagedVoice(options, platform, arch)
  if (!packaged) return undefined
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
    appName: options.appName,
    ...packaged,
    signal: options.signal,
  })
  return packaged.archive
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
