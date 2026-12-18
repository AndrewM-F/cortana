import { Effect } from 'effect'
import { hostSync, runHostOperation } from './operation-effect.ts'
import {
  assertModelCatalogSigningConfiguredEffect,
  stageModelCatalogEffect,
} from './sign-model-catalog-async.ts'

export function runModelCatalogCommand(
  root: string,
  first: string | undefined,
  out: string | undefined,
  env: NodeJS.ProcessEnv,
  signal?: AbortSignal
) {
  const program = Effect.gen(function* () {
    yield* assertModelCatalogSigningConfiguredEffect(root, env)
    if (first === '--check') return undefined
    if (!out)
      return yield* hostSync(() => {
        throw new Error('usage: sign-model-catalog.ts <tag> <staged-tree>')
      })
    return yield* stageModelCatalogEffect({ root, tag: first as string, out })
  })
  return runHostOperation(program, { signal })
}
