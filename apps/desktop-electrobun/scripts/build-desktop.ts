import {
  assertPosixLaunchLeaseTarget,
  parseDesktopBuildEnvironment,
  runElectrobunBuild,
  tarEnv,
  type BuildEnv,
  type DesktopBuildEnvironment,
} from '@adea-ai/app-framework/desktop-build'
import { hostedIntelVoiceInputs } from './hosted-intel-voice'
import { verifyArchivedVoiceHelpers } from '@adea-ai/app-framework/voice-build'
import { buildPatchedWindowsInstaller } from '@adea-ai/app-framework/windows-extractor-build'
import { join } from 'node:path'
import { appConfig } from '../src/app-config'

export async function buildDesktop(
  options: {
    environment: DesktopBuildEnvironment
    appName: string
    appRoot: string
    platform?: string
    arch?: string
    env?: BuildEnv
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
  verify({
    appRoot: intel?.appRoot ?? options.appRoot,
    archive,
    appName: options.appName,
    target: arch === 'arm64' ? 'macos-arm64' : 'macos-x64',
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
  await buildDesktop(options)
  verifyPackagedVoiceHelpers(options)
}
