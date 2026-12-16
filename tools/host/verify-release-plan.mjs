import { Effect } from 'effect'
import { hostNative, hostSync, readHostText, runHostOperation } from './operation-effect.mjs'

/** @param {string} plan @param {string} tag @param {string} platform @param {AbortSignal} [signal] */
export function verifyReleasePlan(plan, tag, platform, signal) {
  const program = Effect.gen(function* () {
    const text = yield* hostNative((innerSignal) => readHostText(plan, innerSignal))
    yield* hostSync(() => {
      const keys = new Set(
        JSON.parse(text).objects.map((/** @type {{ key: string }} */ row) => row.key)
      )
      const artifact = `cortana/${tag}/cortana-addon-${tag}-${platform}`
      const required = [artifact, `${artifact}.addon.json`, `cortana/${tag}/model-catalog-v1.json`]
      const missing = required.filter((key) => !keys.has(key))
      if (missing.length)
        throw new Error(
          `refusing: required release assets missing from the plan: ${missing.join(', ')}`
        )
    })
  })
  return runHostOperation(program, { signal })
}
