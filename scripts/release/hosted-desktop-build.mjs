import { runHostedDesktopBuild } from '../../tools/host/hosted-desktop-build.mjs'
import { runHostCli } from '../../tools/host/operation-effect.mjs'
export {
  platforms,
  hostedDesktopIdentity,
  assetNames,
} from '../../tools/host/hosted-desktop-build.mjs'
if (import.meta.main) await runHostCli(runHostedDesktopBuild)
