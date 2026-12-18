import { runInstallerPublication } from '../../tools/host/github-installer-publish.ts'
import { runHostCli } from '../../tools/host/operation-effect.ts'
export { mirrorPublish } from '../../tools/host/github-installer-publish.ts'

if (import.meta.main) {
  try {
    await runHostCli((signal) => runInstallerPublication(undefined, signal))
  } catch (error) {
    console.error(error instanceof Error ? error.message : 'GitHub installer publication failed')
    process.exitCode = 1
  }
}
