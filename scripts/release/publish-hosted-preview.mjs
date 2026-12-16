// Run only after protected GitLab intake. This command never builds installers or promotes Stable.
import { runHostedPreviewPublication } from '../../tools/host/publish-hosted-preview.mjs'
import { runHostCli } from '../../tools/host/operation-effect.mjs'
export {
  admitPreview,
  previewDescriptors,
  stageRuntimeArchiveTool,
  verifyIntake,
} from '../../tools/host/publish-hosted-preview.mjs'

if (import.meta.main) {
  try {
    const completed = await runHostCli(async (signal) => {
      await runHostedPreviewPublication(process.argv.slice(2), process.env, { signal })
      return true
    })
    if (completed)
      console.log(
        'Verified Cortana GitHub unsigned prerelease and Daily feed; no Stable channel change'
      )
  } catch (error) {
    console.error(error instanceof Error ? error.message : 'Cortana preview publication refused')
    process.exitCode = 1
  }
}
