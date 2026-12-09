#!/usr/bin/env node
// Release hook boundary: preflight the signing key or extend a staged upload plan.
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { assertSigningConfigured, stageAddon } from '../../tools/host/sign-addon-manifest.mjs'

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
    assertSigningConfigured(repositoryRoot, process.env)
    if (first !== '--check') {
      if (!out) throw new Error('usage: sign-addon-manifest.mjs <tag> <platform> <staged-tree>')
      for (const object of stageAddon({ tag: first, platform, out: resolve(out) }))
        console.log(`staged ${object.key} (${object.size} bytes, sha256 ${object.sha256})`)
    }
  } catch (error) {
    console.error(`refusing: ${error.message}`)
    process.exit(1)
  }
}
