import { spawnSync } from 'node:child_process'
import { runtimeExecutable } from '@adea-ai/app-framework/toolchain-identity'
import { Cause, Effect, Exit, Result } from 'effect'

/**
 * The cached-task host operation. Its callers supply the process boundary.
 * @param {string[]} args
 */
function orchCommandEffect(args) {
  return Effect.gen(function* () {
    const [expected, ...command] = args
    if (!expected || expected === 'unidentified' || command.length === 0) {
      console.error('orch-command: identified toolchain and Bun arguments are required')
      return 2
    }
    // Only these values are changed so unrelated environment does not affect the cache key.
    process.env.ORCH_TOOLCHAIN = expected
    delete process.env.FORCE_COLOR
    const executable = yield* Effect.sync(() => runtimeExecutable('bun')).pipe(
      Effect.catchDefect((error) =>
        Effect.sync(() => {
          console.error(`orch-command: ${/** @type {Error} */ (error).message}`)
          return undefined
        })
      )
    )
    if (!executable) return 1
    const result = yield* Effect.sync(() => spawnSync(executable, command, { stdio: 'inherit' }))
    if (result.error) console.error(`orch-command: ${result.error.message}`)
    return result.status ?? 1
  })
}

/**
 * Preserve the synchronous Node CLI contract and the original thrown defects.
 * @param {string[]} args
 */
export function runOrchCommand(args) {
  const exit = Effect.runSyncExit(orchCommandEffect(args))
  if (Exit.isSuccess(exit)) return exit.value
  const defect = Cause.findDefect(exit.cause)
  if (Result.isSuccess(defect)) throw defect.success
  throw new Error('orch-command: interrupted')
}
