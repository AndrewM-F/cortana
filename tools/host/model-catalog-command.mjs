import { Effect } from 'effect'
import { hostSync, runHostOperation } from './operation-effect.mjs'
import {
  assertModelCatalogSigningConfiguredEffect,
  stageModelCatalogEffect,
} from './sign-model-catalog-async.mjs'

/** @param {string} root @param {string | undefined} first @param {string | undefined} out @param {NodeJS.ProcessEnv} env @param {AbortSignal} [signal] */
export function runModelCatalogCommand(root, first, out, env, signal) {
  const program = Effect.gen(function* () {
    yield* assertModelCatalogSigningConfiguredEffect(root, env)
    if (first === '--check') return undefined
    if (!out)
      return yield* hostSync(() => {
        throw new Error('usage: sign-model-catalog.mjs <tag> <staged-tree>')
      })
    return yield* stageModelCatalogEffect({ root, tag: /** @type {string} */ (first), out })
  })
  return runHostOperation(program, { signal })
}
