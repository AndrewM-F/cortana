#!/usr/bin/env node

import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { runModelCatalogCommand } from '../../tools/host/model-catalog-command.ts'
import { runHostCli } from '../../tools/host/operation-effect.ts'

export {
  assertModelCatalogSigningConfigured,
  stageModelCatalog,
} from '../../tools/host/sign-model-catalog.ts'

const repositoryRoot = resolve(fileURLToPath(new URL('../..', import.meta.url)))
if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [first, out] = process.argv.slice(2)
  try {
    const object = await runHostCli((signal) =>
      runModelCatalogCommand(
        repositoryRoot,
        first,
        out ? resolve(out) : undefined,
        process.env,
        signal
      )
    )
    if (object) console.log(`staged ${object.key} (${object.size} bytes, sha256 ${object.sha256})`)
  } catch (error) {
    console.error(`refusing: ${error.message}`)
    process.exit(1)
  }
}
