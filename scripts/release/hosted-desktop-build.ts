import { runHostedDesktopBuild } from '../../tools/host/hosted-desktop-build.ts'
import { runHostCli } from '../../tools/host/operation-effect.ts'
export type { HostedDesktopPlatform } from '../../tools/host/hosted-desktop-build.ts'
export {
  platforms,
  hostedDesktopIdentity,
  assetNames,
} from '../../tools/host/hosted-desktop-build.ts'
if (import.meta.main) await runHostCli(runHostedDesktopBuild)
