// This exact candidate check runs only in an admitted, disposable GitHub runner VM.
import { runHostedMacInstallerSmoke, runSmoke } from '../../apps/desktop-electrobun/scripts/smoke'
import { runHostedPreviewCli } from '../../tools/host/hosted-preview-smoke.mjs'

const [mode, launcher, launchVersion] = process.argv.slice(2)
await runHostedPreviewCli({
  mode,
  launcher,
  launchVersion,
  launch: (file, version, signal) => runSmoke(file, 180_000, false, version, undefined, signal),
  launchMac: (bundle, version, signal) =>
    runHostedMacInstallerSmoke(bundle, 180_000, version, signal),
})
