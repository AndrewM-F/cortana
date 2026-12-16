#!/usr/bin/env node

import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { verifySignedModelCatalogFileEffect } from '../../tools/host/check-model-catalog.mjs'
import { runHostCli, runHostOperation } from '../../tools/host/operation-effect.mjs'

export {
  SIGNING_KEY_CONFIG,
  verifySignedModelCatalog,
  verifySignedModelCatalogFile,
} from '../../tools/host/check-model-catalog.mjs'

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [catalogPath] = process.argv.slice(2)
  if (!catalogPath) {
    console.error('usage: check-model-catalog.mjs <signed-catalog.json>')
    process.exit(2)
  }
  try {
    const digest = await runHostCli((signal) =>
      runHostOperation(verifySignedModelCatalogFileEffect(catalogPath), { signal })
    )
    if (digest !== undefined) console.log(`verified model catalog ${digest}`)
  } catch {
    console.error('refusing: model_catalog_signature_invalid')
    process.exit(1)
  }
}
