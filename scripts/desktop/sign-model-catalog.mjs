#!/usr/bin/env node

import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  assertModelCatalogSigningConfigured,
  stageModelCatalog,
} from '../../tools/host/sign-model-catalog.mjs'

export {
  assertModelCatalogSigningConfigured,
  stageModelCatalog,
} from '../../tools/host/sign-model-catalog.mjs'

const repositoryRoot = resolve(fileURLToPath(new URL('../..', import.meta.url)))
if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [first, out] = process.argv.slice(2)
  try {
    assertModelCatalogSigningConfigured(repositoryRoot, process.env)
    if (first !== '--check') {
      if (!out) throw new Error('usage: sign-model-catalog.mjs <tag> <staged-tree>')
      const object = stageModelCatalog({ tag: first, out: resolve(out) })
      console.log(`staged ${object.key} (${object.size} bytes, sha256 ${object.sha256})`)
    }
  } catch (error) {
    console.error(`refusing: ${error.message}`)
    process.exit(1)
  }
}
