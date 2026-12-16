import { runInstallerPublication } from '../../tools/host/github-installer-publish.mjs'
import { runHostCli } from '../../tools/host/operation-effect.mjs'
export { mirrorPublish } from '../../tools/host/github-installer-publish.mjs'

if (import.meta.main) {
  try {
    await runHostCli((signal) => runInstallerPublication(undefined, signal))
  } catch (error) {
    console.error(error instanceof Error ? error.message : 'GitHub installer publication failed')
    process.exitCode = 1
  }
}
