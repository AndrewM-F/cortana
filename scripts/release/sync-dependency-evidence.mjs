#!/usr/bin/env node
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { runEvidenceCommand } from '../../tools/host/sync-dependency-evidence.mjs'
export {
  REGISTRY,
  declaredVersion,
  tarballUrl,
  readTar,
  verifiedArchive,
  restoreReleaseMarker,
  regenerateNotice,
  verifiedPins,
  syncEvidence,
  runEvidenceCommand,
} from '../../tools/host/sync-dependency-evidence.mjs'

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const controller = new AbortController()
  const stop = () => controller.abort()
  process.once('SIGINT', stop)
  process.once('SIGTERM', stop)
  try {
    process.exitCode = await runEvidenceCommand(process.argv.slice(2), {
      signal: controller.signal,
    })
  } catch (error) {
    console.error(error.message)
    process.exitCode = 1
  } finally {
    process.off('SIGINT', stop)
    process.off('SIGTERM', stop)
  }
}
