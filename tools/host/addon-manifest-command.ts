import { Effect } from 'effect'
import { hostSync, runHostOperation } from './operation-effect.ts'
import {
  assertAddonSigningConfiguredEffect,
  stageAddonManifestEffect,
} from './sign-addon-manifest-async.ts'

export function runAddonManifestCommand(
  root: string,
  first: string | undefined,
  platform: string | undefined,
  out: string | undefined,
  env: NodeJS.ProcessEnv,
  signal?: AbortSignal
) {
  const program = Effect.gen(function* () {
    yield* assertAddonSigningConfiguredEffect(root, env)
    if (first === '--check') return undefined
    if (!out)
      return yield* hostSync(() => {
        throw new Error('usage: sign-addon-manifest.ts <tag> <platform> <staged-tree>')
      })
    return yield* stageAddonManifestEffect({
      root,
      tag: first as string,
      platform: platform as string,
      out,
    })
  })
  return runHostOperation(program, { signal })
}
