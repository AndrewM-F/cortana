import {
  assertPosixLaunchLeaseTarget,
  parseDesktopBuildEnvironment,
  runElectrobunBuild,
  tarEnv,
  type BuildEnv,
  type DesktopBuildEnvironment,
} from '@adea-ai/app-framework/desktop-build'
import { buildPatchedWindowsInstaller } from '@adea-ai/app-framework/windows-extractor-build'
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

// stage.ts supplies the update helper and the bundle inputs electrobun.config.ts copies.
if (import.meta.main) {
  await buildDesktop({
    environment: parseDesktopBuildEnvironment(process.argv.slice(2)),
    appName: appConfig.name,
    appRoot: process.cwd(),
  })
}
