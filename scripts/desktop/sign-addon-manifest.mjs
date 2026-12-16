#!/usr/bin/env node
// Release hook boundary: preflight the signing key or extend a staged upload plan.
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { runAddonManifestCommand } from '../../tools/host/addon-manifest-command.mjs'
import { runHostCli } from '../../tools/host/operation-effect.mjs'

export {
  SIGNING_KEY_CONFIG,
  addonAssetNames,
  assertPackagedRuntime,
  assertSigningConfigured,
  stageAddon,
  tarEntries,
} from '../../tools/host/sign-addon-manifest.mjs'

const repositoryRoot = resolve(fileURLToPath(new URL('../..', import.meta.url)))
if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [first, platform, out] = process.argv.slice(2)
  try {
    const objects = await runHostCli((signal) =>
      runAddonManifestCommand(
        repositoryRoot,
        first,
        platform,
        out ? resolve(out) : undefined,
        process.env,
        signal
      )
    )
    if (objects)
      for (const object of objects)
        console.log(`staged ${object.key} (${object.size} bytes, sha256 ${object.sha256})`)
  } catch (error) {
    console.error(`refusing: ${error.message}`)
    process.exit(1)
  }
}
