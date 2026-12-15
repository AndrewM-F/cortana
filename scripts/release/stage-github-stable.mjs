// Protected metadata-only preparation. No provider write, publisher label, channel, or binaries.
import { runStableStaging } from '../../tools/host/stage-github-stable.mjs'
export { ownerRequest, inspectStableCandidate } from '../../tools/host/stage-github-stable.mjs'

if (import.meta.main) {
  try {
    await runStableStaging()
    if (process.exitCode !== 130)
      console.log('Verified five Cortana Stable descriptors in protected staging; no public change')
  } catch {
    console.error(
      'Stable staging refused: protected context, exact release evidence or signing did not match'
    )
    process.exitCode = 1
  }
}
