import { Effect } from 'effect'
import { hostSync, runHostOperation } from './operation-effect.mjs'
import {
  assertAddonSigningConfiguredEffect,
  stageAddonManifestEffect,
} from './sign-addon-manifest-async.mjs'

/** @param {string} root @param {string | undefined} first @param {string | undefined} platform @param {string | undefined} out @param {NodeJS.ProcessEnv} env @param {AbortSignal} [signal] */
export function runAddonManifestCommand(root, first, platform, out, env, signal) {
  const program = Effect.gen(function* () {
    yield* assertAddonSigningConfiguredEffect(root, env)
    if (first === '--check') return undefined
    if (!out)
      return yield* hostSync(() => {
        throw new Error('usage: sign-addon-manifest.mjs <tag> <platform> <staged-tree>')
      })
    return yield* stageAddonManifestEffect({
      root,
      tag: /** @type {string} */ (first),
      platform: /** @type {string} */ (platform),
      out,
    })
  })
  return runHostOperation(program, { signal })
}
