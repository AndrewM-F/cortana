import { runHostedDesktopBuild } from '../../tools/host/hosted-desktop-build.mjs'
export {
  platforms,
  hostedDesktopIdentity,
  assetNames,
} from '../../tools/host/hosted-desktop-build.mjs'
if (import.meta.main) await runHostedDesktopBuild()
