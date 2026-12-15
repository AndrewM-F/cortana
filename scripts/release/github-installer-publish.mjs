import { runInstallerPublication } from '../../tools/host/github-installer-publish.mjs'
export { mirrorPublish } from '../../tools/host/github-installer-publish.mjs'

if (import.meta.main) {
  try {
    await runInstallerPublication()
  } catch (error) {
    console.error(error instanceof Error ? error.message : 'GitHub installer publication failed')
    process.exitCode = 1
  }
}
