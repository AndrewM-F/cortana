import { runtimeExecutable } from '@adea-ai/app-framework/toolchain-identity'
import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.mjs'
import { hostSync, runHostOperation } from './operation-effect.mjs'

/** @param {string[]} args */
function orchCommandEffect(args) {
  return Effect.gen(function* () {
    const [expected, ...command] = args
    if (!expected || expected === 'unidentified' || command.length === 0) {
      yield* Effect.sync(() =>
        console.error('orch-command: identified toolchain and Bun arguments are required')
      )
      return 2
    }
    yield* Effect.sync(() => {
      process.env.ORCH_TOOLCHAIN = expected
      delete process.env.FORCE_COLOR
    })
    const executable = yield* hostSync(() => runtimeExecutable('bun')).pipe(
      Effect.catch((failure) =>
        Effect.sync(() => {
          console.error(
            `orch-command: ${failure.original instanceof Error ? failure.original.message : String(failure.original)}`
          )
          return undefined
        })
      )
    )
    if (!executable) return 1
    const result = yield* runCiProcessEffect({
      command: executable,
      args: command,
      timeoutMs: Infinity,
      inheritStdio: true,
    })
    if (result.error)
      yield* Effect.sync(() => console.error(`orch-command: ${result.error?.message}`))
    return result.code ?? 1
  })
}

/** @param {string[]} args @param {{signal?: AbortSignal}} [options] */
export function runOrchCommand(args, options) {
  return runHostOperation(orchCommandEffect(args), options)
}
